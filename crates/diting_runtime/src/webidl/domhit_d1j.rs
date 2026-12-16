//! Phase D1j: DOM hit-testing candidate machinery (`__ditingPointArgs` and
//! `__ditingHitCandidates`), split out of `domhit_prep_d1j.rs`.

use std::collections::HashMap;
use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::make_native_fn;
use super::tail_dom_canvas::{alloc_patch_slot, read_patch_slot};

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
    let mut steps = 0usize;
    while let Some(p) = cur {
        if steps >= 16_384 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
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

pub(super) unsafe extern "C" fn cb_point_args(info: *const FunctionCallbackInfo) {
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
        cur =
            get_prop(scope, o, "parentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
    let Some(arr) = get_prop(scope, global, "__diting_modalDialogs")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return out;
    };
    let ok = v8_str(scope, "open");
    for i in 0..arr.length() {
        if let Some(dlg) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if get_prop(scope, dlg, "isConnected").is_some_and(|v| v.boolean_value(scope))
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

pub(super) unsafe extern "C" fn cb_hit_candidates(info: *const FunctionCallbackInfo) {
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
    let this = args.this();
    let main_doc =
        get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(this.into()));
    let (w, h) = if main_doc {
        let mw = get_prop(scope, global, "innerWidth")
            .and_then(|v| v.number_value(scope))
            .filter(|v| *v != 0.0 && !v.is_nan())
            .unwrap_or(1280.0);
        let mh = get_prop(scope, global, "innerHeight")
            .and_then(|v| v.number_value(scope))
            .filter(|v| *v != 0.0 && !v.is_nan())
            .unwrap_or(720.0);
        (mw, mh)
    } else {
        let ivp = get_prop(scope, this, "documentElement")
            .filter(|v| v.is_object())
            .and_then(|de| call_global(scope, global, "_ditingIframeViewport", &[de]))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let iw = ivp
            .and_then(|o| get_prop(scope, o, "w"))
            .and_then(|v| v.number_value(scope))
            .filter(|v| v.is_finite() && *v > 0.0)
            .or_else(|| {
                get_prop(scope, this, "_iframeEl")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
                get_prop(scope, this, "_iframeEl")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
        if let Some(ops) =
            get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let nx = v8::Number::new(scope, x);
            let ny = v8::Number::new(scope, y);
            if let Some(res) = call_method(scope, ops, "op_hit_test_point", &[nx.into(), ny.into()])
            {
                if !res.is_null() {
                    if let Ok(ids) = Local::<v8::Array>::try_from(res) {
                        let len = ids.length();
                        let mut wrapped = Vec::with_capacity(len as usize);
                        for i in 0..len {
                            if let Some(idv) = ids.get_index(scope, i) {
                                if let Some(el) = call_global(scope, global, "_wrapEl", &[idv])
                                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
        let sx = get_prop(scope, global, "scrollX")
            .and_then(|v| v.number_value(scope))
            .filter(|v| !v.is_nan())
            .unwrap_or(0.0);
        let sy = get_prop(scope, global, "scrollY")
            .and_then(|v| v.number_value(scope))
            .filter(|v| !v.is_nan())
            .unwrap_or(0.0);
        (sx, sy)
    } else {
        let win = get_prop(scope, this, "defaultView")
            .or_else(|| get_prop(scope, this, "_win"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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

    let ordered: Vec<Local<v8::Object>> = cands.into_iter().map(|(el, _, _)| el).collect();
    let out = filter_inert_and_order_modals(scope, global, ordered);
    rv.set(out.into());
}

pub(super) unsafe extern "C" fn cb_hit_target(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(x) = args.get(0).number_value(scope).filter(|n| n.is_finite()) else {
        rv.set_null();
        return;
    };
    let Some(y) = args.get(1).number_value(scope).filter(|n| n.is_finite()) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(mut doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
        let cand_el = get_prop(tc, global, "__ditingHitCandidates")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|f| f.call(tc, doc.into(), &[px.into(), py.into()]))
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .filter(|a| a.length() > 0)
            .and_then(|a| a.get_index(tc, 0))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            tc.reset();
        }
        let el_opt = cand_el.or_else(|| {
            let e = call_method(tc, doc, "elementFromPoint", &[px.into(), py.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
        let Some(idoc) =
            get_prop(tc, el, "_iframeDoc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        if let Some(r) = call_method(tc, el, "getBoundingClientRect", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            ox += get_prop(tc, r, "left")
                .and_then(|v| v.number_value(tc))
                .unwrap_or(0.0);
            oy += get_prop(tc, r, "top")
                .and_then(|v| v.number_value(tc))
                .unwrap_or(0.0);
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
}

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
