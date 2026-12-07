//! Phase D1j: DOM hit-testing candidate machinery and dynamic insertion preparation pipeline.
//!
//! Replaces:
//! - `domhit.js`
//! - `insertion_prep.js`

use std::collections::{HashMap, HashSet};
use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, read_patch_slot};

pub(crate) fn domhit_prep_d1j_external_refs() -> [RawCb; 12] {
    [
        cb_point_args,
        cb_hit_candidates,
        cb_prepare_inserted_subtree,
        cb_prepare_inserted_styles_in,
        cb_prepare_inserted_stylesheet_links_in,
        cb_prepare_inserted_stylesheet_link,
        cb_prepare_initial_stylesheets,
        cb_fire_parser_script_event,
        cb_style_load_timer,
        cb_fire_link_event_timer,
        cb_sheet_fetch_settled,
        cb_sheet_fetch_rejected,
    ]
}

// =========================================================================
// domhit.js: __ditingPointArgs & __ditingHitCandidates
// =========================================================================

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
        v8::json::parse(tc, rs).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    }?;
    let len = arr.length();
    if len == 0 {
        return None;
    }
    let mut map = HashMap::with_capacity(len as usize);
    for i in 0..len {
        if let Some(id) = arr.get_index(scope, i).and_then(|v| v.int32_value(scope)) {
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
    let nid = get_prop(scope, el, "_nid")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if let Some(&v) = rank.get(&nid) {
        return v;
    }
    let mut cur =
        get_prop(scope, el, "parentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    while let Some(p) = cur {
        let pnid = get_prop(scope, p, "_nid")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if let Some(&pv) = rank.get(&pnid) {
            return pv;
        }
        cur =
            get_prop(scope, p, "parentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    -1
}

fn hit_universe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    all: Local<'s, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out: Vec<Local<'s, v8::Object>> = Vec::new();
    let len = get_prop(scope, all, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    out.reserve(len as usize);
    for i in 0..len {
        if let Some(el) = all
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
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
        v8::json::parse(tc, rs).and_then(|v| Local::<v8::Array>::try_from(v).ok())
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
        if let Some(row) = table
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let host = row.get_index(scope, 0).and_then(|v| v.int32_value(scope));
            let root = row.get_index(scope, 1).and_then(|v| v.int32_value(scope));
            let mode = row
                .get_index(scope, 2)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "open".to_string());
            if let (Some(h), Some(r)) = (host, root) {
                by_host.insert(h, (r, mode));
            }
        }
    }
    let cache =
        get_prop(scope, global, "_cache").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let sr_ctor =
        get_prop(scope, global, "ShadowRoot").and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let star = v8_str(scope, "*");
    let mut oi = 0usize;
    while oi < out.len() {
        let cur = out[oi];
        oi += 1;
        let nid = get_prop(scope, cur, "_nid")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let Some((root_nid, mode)) = by_host.get(&nid).cloned() else {
            continue;
        };
        let rn = v8::Integer::new(scope, root_nid);
        let mut root = cache
            .and_then(|c| call_method(scope, c, "get", &[rn.into()]))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if root.is_none() {
            if let Some(ctor) = sr_ctor {
                let init = v8::Object::new(scope);
                let mv = v8_str(scope, &mode);
                set_prop(scope, init, "mode", mv.into());
                if let Some(r) = ctor.new_instance(scope, &[rn.into(), cur.into(), init.into()]) {
                    if let Some(c) = cache {
                        let _ = call_method(scope, c, "set", &[rn.into(), r.into()]);
                    }
                    let srk = v8_str(scope, "_shadowRoot");
                    let _ =
                        call_global(scope, global, "__def", &[cur.into(), srk.into(), r.into()]);
                    root = Some(r);
                }
            }
        }
        if let Some(r) = root {
            let sub = {
                v8::tc_scope!(let tc, scope);
                call_method(tc, r, "querySelectorAll", &[star.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            };
            if let Some(sub) = sub {
                let slen = get_prop(scope, sub, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for k in 0..slen {
                    if let Some(el) = sub
                        .get_index(scope, k)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        out.push(el);
                    }
                }
            }
        }
    }
    out
}

unsafe extern "C" fn cb_point_args(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
}

unsafe extern "C" fn cb_hit_candidates(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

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
    let w = get_prop(scope, global, "innerWidth")
        .and_then(|v| v.number_value(scope))
        .filter(|v| *v != 0.0 && !v.is_nan())
        .unwrap_or(1280.0);
    let h = get_prop(scope, global, "innerHeight")
        .and_then(|v| v.number_value(scope))
        .filter(|v| *v != 0.0 && !v.is_nan())
        .unwrap_or(720.0);
    if x < 0.0 || y < 0.0 || x > w || y > h {
        rv.set(v8::null(scope).into());
        return;
    }
    let this = args.this();
    let main_doc =
        get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(this.into()));

    // Fast path: native Rust hit-test op
    if main_doc {
        if let Some(ops) =
            get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let nx = v8::Number::new(scope, x);
            let ny = v8::Number::new(scope, y);
            if let Some(res) = call_method(scope, ops, "op_hit_test_point", &[nx.into(), ny.into()])
            {
                if !res.is_null() {
                    if let Ok(ids) = Local::<v8::Array>::try_from(res) {
                        let out = v8::Array::new(scope, 0);
                        let mut oi = 0u32;
                        let len = ids.length();
                        for i in 0..len {
                            if let Some(idv) = ids.get_index(scope, i) {
                                if let Some(el) = call_global(scope, global, "_wrapEl", &[idv]) {
                                    if el.boolean_value(scope) {
                                        out.set_index(scope, oi, el);
                                        oi += 1;
                                    }
                                }
                            }
                        }
                        rv.set(out.into());
                        return;
                    }
                }
            }
        }
    }

    let sx = if main_doc {
        get_prop(scope, global, "scrollX")
            .and_then(|v| v.number_value(scope))
            .filter(|v| !v.is_nan())
            .unwrap_or(0.0)
    } else {
        0.0
    };
    let sy = if main_doc {
        get_prop(scope, global, "scrollY")
            .and_then(|v| v.number_value(scope))
            .filter(|v| !v.is_nan())
            .unwrap_or(0.0)
    } else {
        0.0
    };
    let gx = x + sx;
    let gy = y + sy;
    let epoch = call_global(scope, global, "_ditingEpochNow", &[])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);

    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let cache_arr =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok());

    let mut reuse_entries: Option<Local<v8::Array>> = None;
    if let Some(ca) = cache_arr {
        if let Some(cobj) = ca
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let same = get_prop(scope, cobj, "doc").is_some_and(|v| v.strict_equals(this.into()))
                && get_prop(scope, cobj, "epoch").and_then(|v| v.number_value(scope))
                    == Some(epoch)
                && get_prop(scope, cobj, "sx").and_then(|v| v.number_value(scope)) == Some(sx)
                && get_prop(scope, cobj, "sy").and_then(|v| v.number_value(scope)) == Some(sy)
                && get_prop(scope, cobj, "w").and_then(|v| v.number_value(scope)) == Some(w)
                && get_prop(scope, cobj, "h").and_then(|v| v.number_value(scope)) == Some(h);
            if same {
                reuse_entries = get_prop(scope, cobj, "entries")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok());
            }
        }
    }

    let entries = if let Some(e) = reuse_entries {
        e
    } else {
        let star = v8_str(scope, "*");
        let all_raw = call_method(scope, this, "querySelectorAll", &[star.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
            let Some(r) = call_method(scope, el, "getBoundingClientRect", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let rw = get_prop(scope, r, "width")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let rh = get_prop(scope, r, "height")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            if rw == 0.0 || rh == 0.0 {
                continue;
            }
            let rl = get_prop(scope, r, "left")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let rt = get_prop(scope, r, "top")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let rr = get_prop(scope, r, "right")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let rb = get_prop(scope, r, "bottom")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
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
        let rl = entries
            .get_index(scope, ei)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let rt = entries
            .get_index(scope, ei + 1)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let rr = entries
            .get_index(scope, ei + 2)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let rb = entries
            .get_index(scope, ei + 3)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        if x >= rl && x < rr && y >= rt && y < rb {
            if let Some(el) = entries
                .get_index(scope, ei + 4)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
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
                                v8::json::parse(tc, ls)
                                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                            };
                            if let Some(ga) = garr {
                                if ga.length() == 10 {
                                    let mut g = [0.0f64; 10];
                                    for (gi, slot) in g.iter_mut().enumerate() {
                                        *slot = ga
                                            .get_index(scope, gi as u32)
                                            .and_then(|v| v.number_value(scope))
                                            .unwrap_or(0.0);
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

    let out = v8::Array::new(scope, cands.len() as i32);
    for (i, (el, _, _)) in cands.into_iter().enumerate() {
        out.set_index(scope, i as u32, el.into());
    }
    rv.set(out.into());
}

pub fn install_domhit(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let cache_box = v8::Array::new(scope, 1);
    let nv = v8::null(scope);
    cache_box.set_index(scope, 0, nv.into());
    let slot = alloc_patch_slot(scope, global, cache_box.into());
    let data: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let fn_cands = mk_fn(scope, cb_hit_candidates, "__ditingHitCandidates", 2, data);
    let fn_args = make_native_fn(scope, cb_point_args, "__ditingPointArgs", 4, None).unwrap();
    install_hidden_val(scope, global, "__ditingHitCandidates", fn_cands.into());
    install_hidden_val(scope, global, "__ditingPointArgs", fn_args.into());
}

// =========================================================================
// insertion_prep.js: dynamic insertion pipeline & parser script events
// =========================================================================

fn fire_link_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_type: &str,
) {
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let ts = v8_str(scope, ev_type);
    v8::tc_scope!(let tc, scope);
    if let Some(ev) = ev_ctor.new_instance(tc, &[ts.into()]) {
        let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
    }
}

fn schedule_zero_timeout(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
) {
    let zero = v8::Integer::new(scope, 0);
    let _ = call_global(scope, global, "setTimeout", &[cb.into(), zero.into()]);
}

unsafe extern "C" fn cb_style_load_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let in_doc = call_global(scope, global, "_nodeInDocument", &[el.into()])
        .is_some_and(|v| v.boolean_value(scope));
    if in_doc {
        fire_link_event(scope, global, el, "load");
    }
}

unsafe extern "C" fn cb_fire_link_event_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(el) = arr
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ev_type = arr
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "load".to_string());
    fire_link_event(scope, global, el, &ev_type);
}

fn prepare_styles_in(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Value>,
    conn_known: bool,
    scan_list: Local<'_, v8::Value>,
) {
    if !root.boolean_value(scope) || !conn_known {
        return;
    }
    let Ok(list) = Local::<v8::Array>::try_from(scan_list) else {
        return;
    };
    let mut seen: HashSet<i64> = HashSet::new();
    let mut styles: Vec<Local<v8::Object>> = Vec::new();
    let len = list.length();
    for i in 0..len {
        let Some(v) = list.get_index(scope, i) else {
            continue;
        };
        let nid = v.number_value(scope).unwrap_or(0.0) as i64;
        if seen.contains(&nid) {
            continue;
        }
        let nv = v8::Number::new(scope, nid as f64);
        if let Some(el) = call_global(scope, global, "_wrapEl", &[nv.into()])
            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
        {
            styles.push(el);
            seen.insert(nid);
        }
    }
    for el in styles {
        let cb = mk_fn(scope, cb_style_load_timer, "", 0, el.into());
        schedule_zero_timeout(scope, global, cb);
    }
}

fn schedule_link_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_type: &str,
) {
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, el.into());
    let ts = v8_str(scope, ev_type);
    pair.set_index(scope, 1, ts.into());
    let cb = mk_fn(scope, cb_fire_link_event_timer, "", 0, pair.into());
    schedule_zero_timeout(scope, global, cb);
}

fn report_sheet_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    link: Local<'_, v8::Object>,
    abs: &str,
    msg: &str,
) {
    if let Some(cons) =
        get_prop(scope, global, "console").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let pfx = v8_str(scope, &format!("Dynamic stylesheet fetch error ({abs}):"));
        let mv = v8_str(scope, msg);
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, cons, "error", &[pfx.into(), mv.into()]);
    }
    fire_link_event(scope, global, link, "error");
}

unsafe extern "C" fn cb_sheet_fetch_settled(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(link) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let abs = ctx
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let t0 = ctx
        .get_index(scope, 2)
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let is_sheet = ctx
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope));
    let cache_as_sheet = ctx
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope));

    if let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
    }

    let raw_resp = args.get(0).to_rust_string_lossy(scope);
    let rs = v8_str(scope, &raw_resp);
    let parsed = {
        v8::tc_scope!(let tc, scope);
        v8::json::parse(tc, rs).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    let Some(parsed) = parsed else {
        report_sheet_error(scope, global, link, &abs, "Invalid JSON response");
        return;
    };

    let abs_v = v8_str(scope, &abs);
    let init_v = v8_str(scope, "link");
    let opts = v8::Object::new(scope);
    let rb = v8::Boolean::new(scope, is_sheet);
    set_prop(scope, opts, "renderBlocking", rb.into());
    {
        v8::tc_scope!(let tc, scope);
        let _ = call_global(
            tc,
            global,
            "__recordFetchTiming",
            &[t0, abs_v.into(), init_v.into(), parsed.into(), opts.into()],
        );
    }

    let status = get_prop(scope, parsed, "status")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if !(200.0..=299.0).contains(&status) {
        let why = get_prop(scope, parsed, "error")
            .filter(|v| v.boolean_value(scope))
            .or_else(|| get_prop(scope, parsed, "corsError").filter(|v| v.boolean_value(scope)))
            .map(|v| v.to_rust_string_lossy(scope));
        let msg = match why {
            Some(w) if !w.is_empty() => format!("HTTP {}: {w}", status as i64),
            _ => format!("HTTP {}", status as i64),
        };
        report_sheet_error(scope, global, link, &abs, &msg);
        return;
    }

    if cache_as_sheet {
        if let Some(hdrs) =
            get_prop(scope, parsed, "headers").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let ct_raw = get_prop(scope, hdrs, "content-type")
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let essence = ct_raw
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let nosniff = get_prop(scope, hdrs, "x-content-type-options")
                .filter(|v| !v.is_null_or_undefined())
                .is_some_and(|v| {
                    v.to_rust_string_lossy(scope)
                        .trim()
                        .eq_ignore_ascii_case("nosniff")
                });
            let is_quirks = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|d| {
                    get_prop(scope, d, "doctype").is_none_or(|dt| dt.is_null_or_undefined())
                        || get_prop(scope, d, "compatMode")
                            .is_some_and(|v| v.to_rust_string_lossy(scope) == "BackCompat")
                });
            let same_origin = {
                let final_u = get_prop(scope, parsed, "final_url")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| abs.clone());
                let loc_u = get_prop(scope, global, "location")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|l| get_prop(scope, l, "href"))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                match (url::Url::parse(&final_u), url::Url::parse(&loc_u)) {
                    (Ok(a), Ok(b)) => a.origin() == b.origin(),
                    _ => false,
                }
            };
            let mime_ok = if nosniff {
                essence == "text/css"
            } else if essence.is_empty()
                || essence == "text/css"
                || essence == "application/unknown"
                || essence == "unknown/unknown"
            {
                true
            } else {
                is_quirks && same_origin
            };
            if !mime_ok {
                report_sheet_error(
                    scope,
                    global,
                    link,
                    &abs,
                    &format!("Refused to apply stylesheet from {abs}: MIME type ({ct_raw}) is not text/css"),
                );
                return;
            }
        }
        if let Some(body) = get_prop(scope, parsed, "body").filter(|v| !v.is_null_or_undefined()) {
            let cmd = v8_str(scope, "ext_sheet_put");
            let _ = call_global(scope, global, "_domRaw", &[cmd.into(), abs_v.into(), body]);
            if let Some(map) = get_prop(scope, global, "_extSheetsMap")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                map.set(scope, abs_v.into(), body);
            }
        }
    }
    fire_link_event(scope, global, link, "load");
}

unsafe extern "C" fn cb_sheet_fetch_rejected(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(link) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let abs = ctx
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
    }
    let err = args.get(0);
    let msg = Local::<v8::Object>::try_from(err)
        .ok()
        .and_then(|o| get_prop(scope, o, "message"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| err.to_rust_string_lossy(scope));
    report_sheet_error(scope, global, link, &abs, &msg);
}

fn prepare_stylesheet_link(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    link_val: Local<'_, v8::Value>,
) {
    let Ok(link) = Local::<v8::Object>::try_from(link_val) else {
        return;
    };
    let Some(nid_v) = get_prop(scope, link, "_nid").filter(|v| !v.is_null_or_undefined()) else {
        return;
    };
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let prep_raw = call_method(scope, ops, "op_sheet_prepare", &[nid_v])
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "{}".to_string());
    let ps = v8_str(scope, if prep_raw.is_empty() { "{}" } else { &prep_raw });
    let Some(prep) = v8::json::parse(scope, ps).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let kind = get_prop(scope, prep, "kind")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "inert".to_string());
    if kind != "sheet" && kind != "preload" {
        return;
    }
    let is_sheet = kind == "sheet";
    let as_dest = get_prop(scope, prep, "as")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let cache_as_sheet = is_sheet || as_dest == "style";
    let raw = get_prop(scope, prep, "href")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();

    let base = get_prop(scope, link, "baseURI")
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .or_else(|| {
            get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "baseURI"))
                .filter(|v| v.boolean_value(scope))
        })
        .or_else(|| {
            get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.boolean_value(scope))
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "http://localhost/".to_string());

    let Some(url_ctor) =
        get_prop(scope, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let raw_v = v8_str(scope, &raw);
    let base_v = v8_str(scope, &base);
    let abs_url = {
        v8::tc_scope!(let tc, scope);
        url_ctor
            .new_instance(tc, &[raw_v.into(), base_v.into()])
            .and_then(|u| get_prop(tc, u, "href"))
            .map(|v| v.to_rust_string_lossy(tc))
    };
    let Some(abs) = abs_url else {
        return;
    };

    if let Some(bodies) = call_global(scope, global, "_extSheetBodies", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let ak = v8_str(scope, &abs);
        if bodies
            .get(scope, ak.into())
            .is_some_and(|v| !v.is_null_or_undefined())
        {
            schedule_link_event(scope, global, link, "load");
            return;
        }
        let rk = v8_str(scope, &format!("\u{0}rejected_sheet:{abs}"));
        if bodies
            .get(scope, rk.into())
            .is_some_and(|v| !v.is_null_or_undefined())
        {
            schedule_link_event(scope, global, link, "error");
            return;
        }
    }
    if abs
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"))
    {
        match super::script_prep_d1l::decode_data_text_url_rust(&abs) {
            Ok(decoded) => {
                if cache_as_sheet {
                    let abs_v = v8_str(scope, &abs);
                    let body = v8_str(scope, &decoded);
                    let cmd = v8_str(scope, "ext_sheet_put");
                    let _ = call_global(
                        scope,
                        global,
                        "_domRaw",
                        &[cmd.into(), abs_v.into(), body.into()],
                    );
                    if let Some(map) = get_prop(scope, global, "_extSheetsMap")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        map.set(scope, abs_v.into(), body.into());
                    }
                }
                schedule_link_event(scope, global, link, "load");
            }
            Err(msg) => {
                report_sheet_error(scope, global, link, &abs, msg);
            }
        }
        return;
    }

    let loc_href = get_prop(scope, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string());
    let lh_v = v8_str(scope, &loc_href);
    let page_origin = {
        v8::tc_scope!(let tc, scope);
        url_ctor
            .new_instance(tc, &[lh_v.into()])
            .and_then(|u| get_prop(tc, u, "origin"))
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_default()
    };

    let t0 = get_prop(scope, global, "performance")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| call_method(scope, p, "now", &[]))
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());

    let _ = call_method(scope, ops, "op_dyn_script_fetch_begin", &[]);
    let abs_v = v8_str(scope, &abs);
    let get_v = v8_str(scope, "GET");
    let hdr_v = v8_str(scope, "{}");
    let emp_v = v8_str(scope, "");
    let po_v = v8_str(scope, &page_origin);
    let nc_v = v8_str(scope, "no-cors");
    let so_v = v8_str(scope, "same-origin");
    let rf_v = v8_str(scope, "\u{0000}about:client");

    let fetch_res = {
        v8::tc_scope!(let tc, scope);
        let r = call_method(
            tc,
            ops,
            "op_fetch_url",
            &[
                abs_v.into(),
                get_v.into(),
                hdr_v.into(),
                emp_v.into(),
                po_v.into(),
                nc_v.into(),
                so_v.into(),
                rf_v.into(),
            ],
        );
        if tc.has_caught() {
            let msg = tc
                .exception()
                .and_then(|e| Local::<v8::Object>::try_from(e).ok())
                .and_then(|o| get_prop(tc, o, "message"))
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default();
            tc.reset();
            Err(msg)
        } else {
            Ok(r)
        }
    };

    match fetch_res {
        Err(msg) => {
            let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
            report_sheet_error(scope, global, link, &abs, &msg);
        }
        Ok(Some(prom_val)) => {
            let ctx = v8::Array::new(scope, 5);
            ctx.set_index(scope, 0, link.into());
            ctx.set_index(scope, 1, abs_v.into());
            ctx.set_index(scope, 2, t0);
            let bv = v8::Boolean::new(scope, is_sheet);
            ctx.set_index(scope, 3, bv.into());
            let cs = v8::Boolean::new(scope, cache_as_sheet);
            ctx.set_index(scope, 4, cs.into());
            let on_ok = mk_fn(scope, cb_sheet_fetch_settled, "", 1, ctx.into());
            let on_err = mk_fn(scope, cb_sheet_fetch_rejected, "", 1, ctx.into());
            if let Ok(po) = Local::<v8::Object>::try_from(prom_val) {
                if get_prop(scope, po, "then").is_some_and(|v| v.is_function()) {
                    let _ = call_method(scope, po, "then", &[on_ok.into(), on_err.into()]);
                    return;
                }
            }
            if let Some(pctor) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(p) = call_method(scope, pctor, "resolve", &[prom_val])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let _ = call_method(scope, p, "then", &[on_ok.into(), on_err.into()]);
                }
            }
        }
        Ok(None) => {
            let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
        }
    }
}

fn prepare_stylesheet_links_in(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Value>,
    conn_known: bool,
    scan_list: Local<'_, v8::Value>,
) {
    if !root.boolean_value(scope) || !conn_known {
        return;
    }
    let Ok(list) = Local::<v8::Array>::try_from(scan_list) else {
        return;
    };
    let mut seen: HashSet<i64> = HashSet::new();
    let mut links: Vec<Local<v8::Object>> = Vec::new();
    let mut nids_csv = String::new();
    let len = list.length();
    for i in 0..len {
        let Some(v) = list.get_index(scope, i) else {
            continue;
        };
        let nid = v.number_value(scope).unwrap_or(0.0) as i64;
        if i > 0 {
            nids_csv.push(',');
        }
        nids_csv.push_str(&nid.to_string());
        if seen.contains(&nid) {
            continue;
        }
        let nv = v8::Number::new(scope, nid as f64);
        if let Some(el) = call_global(scope, global, "_wrapEl", &[nv.into()])
            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
        {
            links.push(el);
            seen.insert(nid);
        }
    }
    if let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let csv = v8_str(scope, &nids_csv);
        let _ = call_method(scope, ops, "op_sheet_link_reset", &[csv.into()]);
    }
    let sk = v8_str(scope, "_sheetObj");
    for link in links {
        link.delete(scope, sk.into());
        prepare_stylesheet_link(scope, global, link.into());
    }
}

pub(crate) fn prepare_inserted_subtree_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Value>,
    scan: Local<'_, v8::Object>,
    bits: i32,
    anim_state: Option<Local<'_, v8::Array>>,
    is_elem_known: bool,
) {
    if (bits & 0x001) == 0 || !root.boolean_value(scope) {
        return;
    }
    if (bits & 0x080) != 0 {
        let tv = v8::Boolean::new(scope, true);
        let _ = call_global(
            scope,
            global,
            "__upgradeCustomElementsIn",
            &[root, tv.into(), scan.into()],
        );
    }
    if (bits & 0x008) != 0 {
        let sk =
            v8::String::new_from_one_byte(scope, b"s", v8::NewStringType::Internalized).unwrap();
        if let Some(s_arr) = scan
            .get(scope, sk.into())
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let mut scripts: Vec<Local<v8::Object>> = Vec::new();
            let mut seen: HashSet<i64> = HashSet::new();
            let slen = s_arr.length();
            for i in 0..slen {
                let Some(nv) = s_arr.get_index(scope, i) else {
                    continue;
                };
                let n = nv.number_value(scope).unwrap_or(0.0);
                let num_v = v8::Number::new(scope, n);
                if let Some(script) = call_global(scope, global, "_wrapEl", &[num_v.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let snid = get_prop(scope, script, "_nid")
                        .and_then(|v| v.integer_value(scope))
                        .unwrap_or(0);
                    if seen.insert(snid) {
                        scripts.push(script);
                    }
                }
            }
            for script in scripts {
                let _ = call_global(scope, global, "__prepareInsertedScript", &[script.into()]);
            }
        }
    }
    if (bits & 0x010) != 0 {
        let lk =
            v8::String::new_from_one_byte(scope, b"l", v8::NewStringType::Internalized).unwrap();
        if let Some(l_arr) = scan
            .get(scope, lk.into())
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .filter(|a| a.length() > 0)
        {
            prepare_stylesheet_links_in(scope, global, root, true, l_arr.into());
        }
    }
    if (bits & 0x020) != 0 {
        let yk =
            v8::String::new_from_one_byte(scope, b"y", v8::NewStringType::Internalized).unwrap();
        if let Some(y_arr) = scan
            .get(scope, yk.into())
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .filter(|a| a.length() > 0)
        {
            prepare_styles_in(scope, global, root, true, y_arr.into());
        }
    }
    super::anim_lifecycle_d1n::schedule_anim_insert_direct(
        scope,
        global,
        anim_state,
        root,
        is_elem_known,
    );
}

unsafe extern "C" fn cb_prepare_inserted_subtree(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let root = args.get(0);
    if !root.boolean_value(scope) {
        return;
    }
    let Ok(scan) = Local::<v8::Object>::try_from(args.get(1)) else {
        return;
    };
    let Some(s_arr) = get_prop(scope, scan, "s").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let conn = get_prop(scope, scan, "c").is_some_and(|v| v.boolean_value(scope));
    if !conn {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let tv = v8::Boolean::new(scope, true);
    let _ = call_global(
        scope,
        global,
        "__upgradeCustomElementsIn",
        &[root, tv.into(), scan.into()],
    );

    let mut scripts: Vec<Local<v8::Object>> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    let slen = s_arr.length();
    for i in 0..slen {
        let Some(nv) = s_arr.get_index(scope, i) else {
            continue;
        };
        let n = nv.number_value(scope).unwrap_or(0.0);
        let num_v = v8::Number::new(scope, n);
        if let Some(script) = call_global(scope, global, "_wrapEl", &[num_v.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let snid = get_prop(scope, script, "_nid")
                .and_then(|v| v.integer_value(scope))
                .unwrap_or(0);
            if seen.insert(snid) {
                scripts.push(script);
            }
        }
    }
    for script in scripts {
        let _ = call_global(scope, global, "__prepareInsertedScript", &[script.into()]);
    }
    if let Some(l_arr) =
        get_prop(scope, scan, "l").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if l_arr.length() > 0 {
            prepare_stylesheet_links_in(scope, global, root, conn, l_arr.into());
        }
    }
    if let Some(y_arr) =
        get_prop(scope, scan, "y").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if y_arr.length() > 0 {
            prepare_styles_in(scope, global, root, conn, y_arr.into());
        }
    }
    let _ = call_global(scope, global, "_scheduleAnimationCheck", &[root, tv.into()]);
}

unsafe extern "C" fn cb_prepare_inserted_styles_in(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let conn = args.get(1).boolean_value(scope);
    prepare_styles_in(scope, global, args.get(0), conn, args.get(2));
}

unsafe extern "C" fn cb_prepare_inserted_stylesheet_links_in(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let conn = args.get(1).boolean_value(scope);
    prepare_stylesheet_links_in(scope, global, args.get(0), conn, args.get(2));
}

unsafe extern "C" fn cb_prepare_inserted_stylesheet_link(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    prepare_stylesheet_link(scope, global, args.get(0));
}

unsafe extern "C" fn cb_prepare_initial_stylesheets(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(root) = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "documentElement"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let nid = get_prop(scope, root, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
    let scan = call_global(scope, global, "_scanSubtree", &[nid])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|o| get_prop(scope, *o, "s").is_some_and(|v| v.is_array()));
    let empty_y: Local<v8::Value> = v8::Array::new(scope, 0).into();
    let empty_l: Local<v8::Value> = v8::Array::new(scope, 0).into();
    let y_list = scan
        .and_then(|s| get_prop(scope, s, "y"))
        .unwrap_or(empty_y);
    let l_list = scan
        .and_then(|s| get_prop(scope, s, "l"))
        .unwrap_or(empty_l);
    prepare_styles_in(scope, global, root.into(), true, y_list);
    prepare_stylesheet_links_in(scope, global, root.into(), true, l_list);
    if let Some(sc) = scan {
        if get_prop(scope, sc, "f")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .is_some_and(|a| a.length() > 0)
        {
            let _ = call_global(
                scope,
                global,
                "_registerIframesIn",
                &[root.into(), sc.into()],
            );
        }
    }
}

unsafe extern "C" fn cb_fire_parser_script_event(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let nid = args.get(0).number_value(scope).unwrap_or(0.0);
    let nv = v8::Number::new(scope, nid);
    let Some(el) = call_global(scope, global, "_wrapEl", &[nv.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ev_type = args.get(1).to_rust_string_lossy(scope);
    schedule_link_event(scope, global, el, &ev_type);
}

pub fn install_insertion_prep(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let f_sub = make_native_fn(
        scope,
        cb_prepare_inserted_subtree,
        "__prepareInsertedSubtree",
        2,
        None,
    )
    .unwrap();
    let f_st = make_native_fn(
        scope,
        cb_prepare_inserted_styles_in,
        "__prepareInsertedStylesIn",
        3,
        None,
    )
    .unwrap();
    let f_lks = make_native_fn(
        scope,
        cb_prepare_inserted_stylesheet_links_in,
        "__prepareInsertedStylesheetLinksIn",
        3,
        None,
    )
    .unwrap();
    let f_lk = make_native_fn(
        scope,
        cb_prepare_inserted_stylesheet_link,
        "__prepareInsertedStylesheetLink",
        1,
        None,
    )
    .unwrap();
    let f_init = make_native_fn(
        scope,
        cb_prepare_initial_stylesheets,
        "__prepareInitialStylesheets",
        0,
        None,
    )
    .unwrap();
    let f_ps = make_native_fn(scope, cb_fire_parser_script_event, "", 2, None).unwrap();

    set_prop(scope, global, "__fireParserScriptEvent", f_ps.into());
    install_hidden_val(scope, global, "__prepareInitialStylesheets", f_init.into());
    install_hidden_val(scope, global, "__prepareInsertedStylesIn", f_st.into());
    install_hidden_val(
        scope,
        global,
        "__prepareInsertedStylesheetLink",
        f_lk.into(),
    );
    install_hidden_val(
        scope,
        global,
        "__prepareInsertedStylesheetLinksIn",
        f_lks.into(),
    );
    install_hidden_val(scope, global, "__prepareInsertedSubtree", f_sub.into());
}
