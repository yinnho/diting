//! DOM hit-testing candidate machinery (`__ditingPointArgs` and
//! `__ditingHitCandidates`), split out of `domhit_prep_d1j.rs`.

use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_f64, idx_obj, istr, priv_get, priv_get_arr, priv_get_obj, prop_arr,
    prop_f64, prop_fn, prop_obj, prop_u32, read_slot_arr, webidl_cb,
};

#[inline]
fn iget<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    key: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let k = istr(scope, key);
    obj.get(scope, k.into())
}

#[inline]
fn iget_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    key: &[u8],
) -> Option<Local<'s, v8::Object>> {
    iget(scope, obj, key).and_then(as_obj)
}

#[inline]
fn iget_f64(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &[u8],
) -> Option<f64> {
    iget(scope, obj, key).and_then(|v| v.number_value(scope))
}
use std::collections::HashMap;
use v8::{self, Local};

use super::dom_shims_core::install_hidden_val;
use super::dom_wrap_sel::mk_fn;
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

fn paint_ranks(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
) -> Option<HashMap<i32, i32>> {
    let order = crate::layout_host::with_layout_host_ref(scope, |h| h.paint_order())?;
    if order.is_empty() {
        return None;
    }
    let mut map = HashMap::with_capacity(order.len());
    for (i, id) in order.into_iter().enumerate() {
        map.insert(id, i as i32);
    }
    Some(map)
}

fn paint_rank_of(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    rank: &HashMap<i32, i32>,
) -> i32 {
    let nid = crate::dom_wrapper::dom_node_nid(scope, el).unwrap_or(0);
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
        let pnid = crate::dom_wrapper::dom_node_nid(scope, p).unwrap_or(0);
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
    let hosts =
        crate::dom_direct::with_dom_tree_ref(scope, |d| d.shadow_hosts()).unwrap_or_default();
    if hosts.is_empty() {
        return out;
    }
    let mut by_host: HashMap<i32, (i32, bool)> = HashMap::with_capacity(hosts.len());
    for (h, r, is_closed) in hosts {
        by_host.insert(h as i32, (r as i32, is_closed));
    }
    let star = v8_str(scope, "*");
    let mut oi = 0usize;
    while oi < out.len() {
        let cur = out[oi];
        oi += 1;
        let nid = crate::dom_wrapper::dom_node_nid(scope, cur).unwrap_or(0);
        let Some(&(root_nid, is_closed)) = by_host.get(&nid) else {
            continue;
        };
        let mut root = crate::dom_wrapper::wrapper_get(scope, root_nid);
        if root.is_none()
            && let Some(r) = super::dom_wrap_sel::mint_shadow_root(
                scope,
                global,
                root_nid,
                cur.into(),
                is_closed,
                false,
                false,
                false,
                false,
            )
        {
            crate::dom_wrapper::wrapper_insert_strong(scope, root_nid, r);
            let srk = v8_str(scope, "_shadowRoot");
            let _ = call_global(scope, global, "__def", &[cur.into(), srk.into(), r.into()]);
            root = Some(r);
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

#[inline]
fn coerce_point_coord(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> Option<f64> {
    if v.is_number() {
        v.number_value(scope)
    } else {
        v.to_number(scope).map(|n| n.value())
    }
}

pub(crate) fn validate_point_args(
    scope: &mut v8::PinScope<'_, '_>,
    name: &str,
    argc: i32,
    xv: Local<'_, v8::Value>,
    yv: Local<'_, v8::Value>,
) -> Option<(f64, f64)> {
    if argc < 2 {
        let msg = format!(
            "Failed to execute '{name}' on 'Document': 2 arguments required, but only {argc} present."
        );
        throw_type_error(scope, &msg);
        return None;
    }
    let x = coerce_point_coord(scope, xv)?;
    let y = coerce_point_coord(scope, yv)?;
    if !x.is_finite() || !y.is_finite() {
        let msg = format!(
            "Failed to execute '{name}' on 'Document': The provided double value is non-finite."
        );
        throw_type_error(scope, &msg);
        return None;
    }
    Some((x, y))
}

webidl_cb!(pub(crate) fn cb_point_args(scope, args) {
    let n = args.get(1).number_value(scope).unwrap_or(0.0);
    if n < 2.0 {
        let name = args.get(0).to_rust_string_lossy(scope);
        let msg = format!(
            "Failed to execute '{name}' on 'Document': 2 arguments required, but only {} present.",
            n as i64
        );
        throw_type_error(scope, &msg);
        return;
    }
    let Some(x) = coerce_point_coord(scope, args.get(2)) else {
        return;
    };
    let Some(y) = coerce_point_coord(scope, args.get(3)) else {
        return;
    };
    if !x.is_finite() || !y.is_finite() {
        let name = args.get(0).to_rust_string_lossy(scope);
        let msg = format!(
            "Failed to execute '{name}' on 'Document': The provided double value is non-finite."
        );
        throw_type_error(scope, &msg);
    }
});

#[inline]
fn has_inert_attr_ancestor_view(view: &diting_dom::DomReadView<'_>, nid: i32) -> bool {
    let mut cur = Some(diting_dom::NodeId::new(nid as u32));
    for _ in 0..256 {
        let Some(id) = cur else {
            break;
        };
        let Some(n) = view.get(id) else {
            break;
        };
        if n.is_element() && n.get_attribute("inert").is_some() {
            return true;
        }
        cur = n.parent;
    }
    false
}

fn has_inert_attr_ancestor(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    if let Some(nid) = super::domcore_node::nid_i32(scope, el)
        && let Some(hit) = crate::dom_direct::with_dom_tree_ref(scope, |dom| {
            let view = dom.0.read_view();
            has_inert_attr_ancestor_view(&view, nid)
        })
    {
        return hit;
    }
    let ik = istr(scope, b"inert");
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
        cur = iget_obj(scope, o, b"parentElement");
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
    let Some(arr) = priv_get_arr(scope, global, b"diting#g:modalDialogs") else {
        return out;
    };
    let len = arr.length();
    if len == 0 {
        return out;
    }
    let ok = istr(scope, b"open");
    for i in 0..len {
        if let Some(dlg) = idx_obj(scope, arr, i)
            && iget(scope, dlg, b"isConnected").is_some_and(|v| v.boolean_value(scope))
            && call_method(scope, dlg, "hasAttribute", &[ok.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            out.push(dlg);
        }
    }
    out
}

pub(crate) fn filter_inert_and_order_modals_vec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    mut items: Vec<Local<'s, v8::Object>>,
) -> Vec<Local<'s, v8::Object>> {
    if items.is_empty() {
        return items;
    }
    let modals = active_modal_dialogs(scope, global);
    if modals.is_empty() {
        if items.len() == 1 {
            if has_inert_attr_ancestor(scope, items[0]) {
                items.clear();
            }
            return items;
        }
        let mut kept: Vec<Local<'s, v8::Object>> = Vec::with_capacity(items.len());
        for el in items {
            if !has_inert_attr_ancestor(scope, el) {
                kept.push(el);
            }
        }
        return kept;
    }
    let mut kept: Vec<(i32, usize, Local<'s, v8::Object>)> = Vec::with_capacity(items.len());
    for (pos, el) in items.into_iter().enumerate() {
        if has_inert_attr_ancestor(scope, el) {
            continue;
        }
        let mrank = modal_top_layer_rank(scope, &modals, el);
        kept.push((mrank, pos, el));
    }
    kept.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    kept.into_iter().map(|(_, _, el)| el).collect()
}

/// Direct native `Document.prototype.elementFromPoint(x, y)` fast path over warm
/// `LayoutRun` with zero JS `__ditingPointArgs` / `__ditingHitCandidates` calls.
/// Returns `None` only when the Rust layout host cannot answer and the caller
/// must fall back to `__ditingHitCandidates`.
pub(crate) fn doc_elem_from_point_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    this: Local<'s, v8::Object>,
    x: f64,
    y: f64,
) -> Option<Local<'s, v8::Value>> {
    let is_iframe_doc = priv_get(scope, this, b"diting#iframeEl").is_some_and(|v| v.is_object());
    let main_doc = !is_iframe_doc
        && iget(scope, global, b"document").is_some_and(|d| d.strict_equals(this.into()));
    let doc_el = iget_obj(scope, this, b"documentElement");
    let iframe_vp_opt = if !main_doc {
        doc_el.and_then(|de| super::domcore_elem_box::resolve_iframe_vp_cached(scope, global, de))
    } else {
        None
    };
    let (w, h) = if main_doc {
        let mw = iget_f64(scope, global, b"innerWidth")
            .filter(|v| *v != 0.0 && !v.is_nan())
            .unwrap_or(1280.0);
        let mh = iget_f64(scope, global, b"innerHeight")
            .filter(|v| *v != 0.0 && !v.is_nan())
            .unwrap_or(720.0);
        (mw, mh)
    } else if let Some((iw, ih, _)) = iframe_vp_opt {
        (f64::from(iw), f64::from(ih))
    } else {
        let ie = priv_get_obj(scope, this, b"diting#iframeEl");
        let iw = ie
            .and_then(|o| iget_f64(scope, o, b"clientWidth"))
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(300.0);
        let ih = ie
            .and_then(|o| iget_f64(scope, o, b"clientHeight"))
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(150.0);
        (iw, ih)
    };
    if x < 0.0 || y < 0.0 || x > w || y > h {
        return Some(v8::null(scope).into());
    }
    let root_nid = doc_el.and_then(|de| super::domcore_node::nid_i32(scope, de))?;
    if !main_doc && iframe_vp_opt.is_none() {
        return None;
    }
    let hit_res = crate::layout_host::with_layout_host_ref(scope, |h| {
        h.hit_test_point(root_nid, iframe_vp_opt, x as f32, y as f32, false)
    })
    .flatten()?;
    match hit_res {
        crate::layout_host::HitTestPointResult::RootHidden => Some(v8::null(scope).into()),
        crate::layout_host::HitTestPointResult::Hits(ids) => {
            if !ids.is_empty() {
                let modals = active_modal_dialogs(scope, global);
                if modals.is_empty() {
                    let non_inert: Vec<i32> = crate::dom_direct::with_dom_tree_ref(scope, |dom| {
                        let view = dom.0.read_view();
                        ids.iter()
                            .copied()
                            .filter(|&id| !has_inert_attr_ancestor_view(&view, id))
                            .collect()
                    })
                    .unwrap_or(ids);
                    for id in non_inert {
                        if let Some(el) =
                            crate::webidl::dom::dom_wrap_sel::wrap_el_nid_fast(scope, global, id)
                        {
                            return Some(el.into());
                        }
                    }
                } else {
                    let mut wrapped = Vec::with_capacity(ids.len());
                    for id in ids {
                        if let Some(el) =
                            crate::webidl::dom::dom_wrap_sel::wrap_el_nid_fast(scope, global, id)
                        {
                            wrapped.push(el);
                        }
                    }
                    let kept = filter_inert_and_order_modals_vec(scope, global, wrapped);
                    if let Some(first) = kept.into_iter().next() {
                        return Some(first.into());
                    }
                }
            }
            let fb = iget(scope, this, b"body")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| doc_el.map(Into::into))
                .unwrap_or_else(|| v8::null(scope).into());
            Some(fb)
        }
    }
}

fn filter_inert_and_order_modals<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    items: Vec<Local<'s, v8::Object>>,
) -> Local<'s, v8::Array> {
    let kept = filter_inert_and_order_modals_vec(scope, global, items);
    let out = v8::Array::new(scope, kept.len() as i32);
    for (i, el) in kept.into_iter().enumerate() {
        out.set_index(scope, i as u32, el.into());
    }
    out
}

webidl_cb!(pub(crate) fn cb_hit_candidates(scope, args, mut rv) {
    let xv = args.get(0);
    let yv = args.get(1);
    if !xv.is_number() || !yv.is_number() {
        rv.set_null();
        return;
    }
    let x = xv.number_value(scope).unwrap_or(f64::NAN);
    let y = yv.number_value(scope).unwrap_or(f64::NAN);
    if !x.is_finite() || !y.is_finite() {
        rv.set_null();
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let is_iframe_doc = priv_get(scope, this, b"diting#iframeEl").is_some_and(|v| v.is_object());
    let main_doc = !is_iframe_doc
        && iget(scope, global, b"document").is_some_and(|d| d.strict_equals(this.into()));
    let doc_el = iget_obj(scope, this, b"documentElement");
    let iframe_vp_opt = if !main_doc {
        doc_el.and_then(|de| super::domcore_elem_box::resolve_iframe_vp_cached(scope, global, de))
    } else {
        None
    };
    let (w, h) = if main_doc {
        let mw = iget_f64(scope, global, b"innerWidth")
            .filter(|v| *v != 0.0 && !v.is_nan())
            .unwrap_or(1280.0);
        let mh = iget_f64(scope, global, b"innerHeight")
            .filter(|v| *v != 0.0 && !v.is_nan())
            .unwrap_or(720.0);
        (mw, mh)
    } else if let Some((iw, ih, _)) = iframe_vp_opt {
        (f64::from(iw), f64::from(ih))
    } else {
        let ie = priv_get_obj(scope, this, b"diting#iframeEl");
        let iw = ie
            .and_then(|o| iget_f64(scope, o, b"clientWidth"))
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(300.0);
        let ih = ie
            .and_then(|o| iget_f64(scope, o, b"clientHeight"))
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(150.0);
        (iw, ih)
    };
    if x < 0.0 || y < 0.0 || x > w || y > h {
        rv.set_null();
        return;
    }

    // Fast path: direct pure-Rust hit-test over warm LayoutRun (main doc & iframes).
    let plural = args.get(2).boolean_value(scope);
    if let Some(root_nid) = doc_el.and_then(|de| super::domcore_node::nid_i32(scope, de))
        && (main_doc || iframe_vp_opt.is_some())
        && let Some(hit_res) = crate::layout_host::with_layout_host_ref(scope, |h| {
            h.hit_test_point(root_nid, iframe_vp_opt, x as f32, y as f32, plural)
        })
        .flatten()
    {
        match hit_res {
            crate::layout_host::HitTestPointResult::RootHidden => {
                rv.set_null();
                return;
            }
            crate::layout_host::HitTestPointResult::Hits(ids) => {
                let mut wrapped = Vec::with_capacity(ids.len());
                for id in ids {
                    if let Some(el) =
                        crate::webidl::dom::dom_wrap_sel::wrap_el_nid_fast(scope, global, id)
                    {
                        wrapped.push(el);
                    }
                }
                let out = filter_inert_and_order_modals(scope, global, wrapped);
                rv.set(out.into());
                return;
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
    let epoch = crate::webidl::core::bootstrap::current_mutation_epoch(scope, global);

    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let cache_arr = read_slot_arr(scope, global, slot);

    let mut reuse_entries: Option<Local<v8::Array>> = None;
    if let Some(ca) = cache_arr
        && let Some(cobj) = idx_obj(scope, ca, 0) {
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
        let is_quirks = get_prop(scope, this, "compatMode")
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "BackCompat");
        let arr = v8::Array::new(scope, 0);
        let mut idx = 0u32;
        for el in all {
            if !get_prop(scope, el, "getBoundingClientRect").is_some_and(|v| v.is_function()) {
                continue;
            }
            if doc_el.is_some_and(|d| d.strict_equals(el.into())) {
                continue;
            }
            let is_body = doc_body.is_some_and(|b| b.strict_equals(el.into()));
            let Some(r) = call_method(scope, el, "getBoundingClientRect", &[]).and_then(as_obj)
            else {
                continue;
            };
            let rl = prop_f64(scope, r, "left").unwrap_or(0.0);
            let rt = prop_f64(scope, r, "top").unwrap_or(0.0);
            let rr = prop_f64(scope, r, "right").unwrap_or(0.0);
            let mut rb = prop_f64(scope, r, "bottom").unwrap_or(0.0);
            let rw = prop_f64(scope, r, "width").unwrap_or(0.0);
            let mut rh = prop_f64(scope, r, "height").unwrap_or(0.0);
            if is_body && is_quirks && h > rt {
                rb = rb.max(h);
                rh = (rb - rt).max(rh);
            }
            if rw == 0.0 || rh == 0.0 {
                continue;
            }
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
        if x >= rl && x < rr && y >= rt && y < rb
            && let Some(el) = idx_obj(scope, entries, ei + 4) {
                let mut outside = false;
                let nid_val = crate::dom_wrapper::dom_node_nid_opt(scope, el);
                if nid_val.is_some_and(|v| !v.is_undefined()) {
                    let nid = nid_val.and_then(|v| v.int32_value(scope)).unwrap_or(0);
                    if let Some(g) =
                        crate::layout_host::with_layout_host_ref(scope, |h| h.local_geom(nid, None)).flatten()
                        && (g[5] != 0.0 || g[6] != 0.0) {
                            let det = g[4] * g[7] - g[5] * g[6];
                            if det != 0.0 {
                                let lx = (g[7] * (gx - g[8]) - g[6] * (gy - g[9])) / det;
                                let ly = (g[4] * (gy - g[9]) - g[5] * (gx - g[8])) / det;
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
                if !outside {
                    let nid = nid_val.and_then(|v| v.int32_value(scope)).unwrap_or(0);
                    cands.push((el, 0, nid));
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

webidl_cb!(pub(crate) fn cb_hit_target(scope, args, mut rv) {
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
            diting_runtime::tc_reset_safe!(tc);
        }
        let el_opt = cand_el.or_else(|| {
            let e =
                call_method(tc, doc, "elementFromPoint", &[px.into(), py.into()]).and_then(as_obj);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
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
    let fn_hit = make_native_fn(scope, cb_hit_target, "hitTarget", 2, None).unwrap();
    install_hidden_val(scope, global, "__ditingHitCandidates", fn_cands.into());
    install_hidden_val(scope, global, "__ditingPointArgs", fn_args.into());
    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:hitTarget", fn_hit.into());
}
