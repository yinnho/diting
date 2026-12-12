//! Native WebIDL `IntersectionObserver` & `IntersectionObserverEntry` (Phase C3b).
//! Replaces `platform/intersection.impl.js`.

use super::convert::{boolean, dom_string, double, fail, illegal_invocation, throw_dom_exception};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::value_families::{
    build_iface, call_method, define_method_on, is_instance_of_global, object_create,
    parse_optional_dict, reflect_construct, require_args, require_new, seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn intersection_external_refs() -> [RawCb; 12] {
    [
        cb_ioe_illegal_ctor,
        cb_ioe_get,
        cb_io_ctor,
        cb_io_prop_get,
        cb_io_disconnect,
        cb_io_observe,
        cb_io_take_records,
        cb_io_unobserve,
        cb_io_fire_microtask,
        cb_io_fire_burst,
        cb_io_mo_cb,
        cb_io_refire_microtask,
    ]
}

const MAX_FIRES: u32 = 256;
const IOE_PROPS: &[&str] = &[
    "time",
    "rootBounds",
    "boundingClientRect",
    "intersectionRect",
    "isIntersecting",
    "isVisible",
    "intersectionRatio",
    "target",
];
const IO_PROPS: &[&str] = &[
    "root",
    "rootMargin",
    "scrollMargin",
    "thresholds",
    "delay",
    "trackVisibility",
];

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn is_margin_token(t: &str) -> bool {
    let num = if let Some(r) = t.strip_suffix("px") {
        r
    } else if let Some(r) = t.strip_suffix('%') {
        r
    } else {
        return false;
    };
    let num = num.strip_prefix('-').unwrap_or(num);
    let b = num.as_bytes();
    if b.is_empty() {
        return false;
    }
    let mut i = 0;
    let mut has_digit = false;
    while i < b.len() && b[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac = i;
        while i < b.len() && b[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
        if !has_digit || (frac == 1 && i == frac) {
            return false;
        }
    }
    has_digit && i == b.len()
}

fn parse_margin(scope: &mut v8::PinScope<'_, '_>, raw: &str, pre: &str) -> Option<String> {
    let toks: Vec<&str> = raw.split_whitespace().collect();
    if toks.is_empty() {
        return Some("0px 0px 0px 0px".to_string());
    }
    if toks.len() > 4 || !toks.iter().all(|t| is_margin_token(t)) {
        throw_dom_exception(
            scope,
            &format!("{pre}: rootMargin must be specified in absolute length units or percent."),
            "SyntaxError",
        );
        return None;
    }
    let t = toks[0];
    let r = toks.get(1).copied().unwrap_or(t);
    let b = toks.get(2).copied().unwrap_or(t);
    let l = toks.get(3).copied().unwrap_or(r);
    Some(format!("{t} {r} {b} {l}"))
}

fn throw_enumerable_range_error(scope: &mut v8::PinScope<'_, '_>, pre: &str, msg: &str) {
    let m = v8::String::new(scope, msg).unwrap();
    let e = v8::Exception::range_error(scope, m);
    if let Ok(obj) = Local::<v8::Object>::try_from(e) {
        let mk = v8::String::new(scope, "message").unwrap();
        let full = v8::String::new(scope, &format!("{pre}: {msg}")).unwrap();
        let _ = obj.define_own_property(scope, mk.into(), full.into(), PropertyAttribute::NONE);
    }
    scope.throw_exception(e);
}

fn ro_rect<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rect: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    if rect.is_null_or_undefined() {
        return v8::null(scope).into();
    }
    let dk = v8::String::new(scope, "DOMRectReadOnly").unwrap();
    global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| call_method(scope, c, "fromRect", &[rect]))
        .unwrap_or_else(|| v8::null(scope).into())
}

fn make_rect_init<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    for (k, v) in [("x", x), ("y", y), ("width", w), ("height", h)] {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = o.set(scope, ks.into(), v8::Number::new(scope, v).into());
    }
    o
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FireMode {
    Initial,
    Burst,
    ChangedOnly,
}

fn parse_margin_px(raw: &str, vw: f64, vh: f64) -> (f64, f64, f64, f64) {
    let mut vals = [0.0f64; 4];
    for (i, tok) in raw.split_whitespace().take(4).enumerate() {
        let base = if i == 0 || i == 2 { vh } else { vw };
        if let Some(n) = tok.strip_suffix("px").and_then(|s| s.parse::<f64>().ok()) {
            vals[i] = n;
        } else if let Some(p) = tok.strip_suffix('%').and_then(|s| s.parse::<f64>().ok()) {
            vals[i] = base * (p / 100.0);
        }
    }
    (vals[0], vals[1], vals[2], vals[3])
}

fn rect_nums(scope: &mut v8::PinScope<'_, '_>, obj: Local<v8::Object>) -> (f64, f64, f64, f64) {
    let xk = v8::String::new(scope, "x").unwrap();
    let yk = v8::String::new(scope, "y").unwrap();
    let wk = v8::String::new(scope, "width").unwrap();
    let hk = v8::String::new(scope, "height").unwrap();
    let x = obj
        .get(scope, xk.into())
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let y = obj
        .get(scope, yk.into())
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let w = obj
        .get(scope, wk.into())
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let h = obj
        .get(scope, hk.into())
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    (x, y, w, h)
}

fn elem_overflow_clip_box(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
) -> Option<(bool, bool, bool, f64, f64, f64, f64)> {
    let gcs_k = v8::String::new(scope, "getComputedStyle").unwrap();
    let cs = global
        .get(scope, gcs_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| f.call(scope, global.into(), &[el.into()]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let prop_str = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> String {
        let ks = v8::String::new(sc, k).unwrap();
        cs.get(sc, ks.into())
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(sc))
            .unwrap_or_default()
    };
    let pos_fixed = prop_str(scope, "position") == "fixed";
    let ox = prop_str(scope, "overflowX");
    let oy = prop_str(scope, "overflowY");
    let ox_clips = !ox.is_empty() && ox != "visible";
    let oy_clips = !oy.is_empty() && oy != "visible";
    let bcr = call_method(scope, el, "getBoundingClientRect", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let (bx, by, bw, bh) = rect_nums(scope, bcr);
    if ox_clips || oy_clips {
        if let Some(g) =
            super::domcore_elem_box_d2::query_client_offset_geom(scope, global, el, false)
        {
            return Some((
                pos_fixed,
                ox_clips,
                oy_clips,
                bx + g[1],
                by + g[0],
                g[2],
                g[3],
            ));
        }
    }
    Some((pos_fixed, ox_clips, oy_clips, bx, by, bw, bh))
}

fn fire_observer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    ctx_arr: Local<v8::Array>,
    obs: Local<v8::Object>,
    st: Local<v8::Object>,
    targets: &[Local<v8::Value>],
    mode: FireMode,
) {
    let is_initial = mode == FireMode::Initial;
    let is_burst = mode == FireMode::Burst;
    let changed_only = mode == FireMode::ChangedOnly;
    let ck = v8::String::new(scope, "connected").unwrap();
    if !st
        .get(scope, ck.into())
        .is_some_and(|v| v.boolean_value(scope))
        || targets.is_empty()
    {
        return;
    }
    if is_burst {
        let bmk = v8::String::new(scope, "burstMutated").unwrap();
        let mutated = st
            .get(scope, bmk.into())
            .is_some_and(|v| v.boolean_value(scope));
        if !mutated {
            return;
        }
        let _ = st.set(scope, bmk.into(), v8::Boolean::new(scope, false).into());
    }
    let fk = v8::String::new(scope, "fires").unwrap();
    let fires = st
        .get(scope, fk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if !is_initial && fires >= MAX_FIRES {
        return;
    }
    let (Some(ep), Some(eslots)) = (
        ctx_arr
            .get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx_arr
            .get_index(scope, 3)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let sk = v8::String::new(scope, "sent").unwrap();
    let Some(sent_wm) = st
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    let iwk = v8::String::new(scope, "innerWidth").unwrap();
    let ihk = v8::String::new(scope, "innerHeight").unwrap();
    let vw = global
        .get(scope, iwk.into())
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n != 0.0 && !n.is_nan())
        .unwrap_or(1280.0);
    let vh = global
        .get(scope, ihk.into())
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n != 0.0 && !n.is_nan())
        .unwrap_or(720.0);

    let root_k = v8::String::new(scope, "root").unwrap();
    let root_el = st
        .get(scope, root_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|o| is_instance_of_global(scope, global, (*o).into(), "Element"));
    let (rb_x, rb_y, rb_w, rb_h) = root_el
        .and_then(|el| elem_overflow_clip_box(scope, global, el))
        .map(|(_, _, _, x, y, w, h)| (x, y, w, h))
        .unwrap_or((0.0, 0.0, vw, vh));
    let rmk = v8::String::new(scope, "rootMargin").unwrap();
    let rm_str = st
        .get(scope, rmk.into())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let (mt, mr, mb, ml) = parse_margin_px(&rm_str, rb_w, rb_h);
    let clip_x0 = rb_x - ml;
    let clip_y0 = rb_y - mt;
    let clip_x1 = rb_x + rb_w + mr;
    let clip_y1 = rb_y + rb_h + mb;

    let mut thresholds: Vec<f64> = Vec::new();
    let thk = v8::String::new(scope, "thresholds").unwrap();
    if let Some(th_arr) = st
        .get(scope, thk.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..th_arr.length() {
            if let Some(n) = th_arr
                .get_index(scope, i)
                .and_then(|v| v.number_value(scope))
            {
                thresholds.push(n);
            }
        }
    }
    if thresholds.is_empty() {
        thresholds.push(0.0);
    }

    let pk = v8::String::new(scope, "performance").unwrap();
    let now_time = global
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| call_method(scope, p, "now", &[]))
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());

    let records = v8::Array::new(scope, 0);
    let mut rec_count = 0u32;
    let conn_k = v8::String::new(scope, "isConnected").unwrap();

    let tvk = v8::String::new(scope, "trackVisibility").unwrap();
    let is_vis = st
        .get(scope, tvk.into())
        .is_some_and(|v| v.boolean_value(scope));

    for &target in targets {
        let is_connected = Local::<v8::Object>::try_from(target)
            .ok()
            .and_then(|to| to.get(scope, conn_k.into()))
            .is_none_or(|v| v.boolean_value(scope));
        let r_obj: Local<v8::Object> = if let Ok(to) = Local::<v8::Object>::try_from(target) {
            call_method(scope, to, "getBoundingClientRect", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .unwrap_or_else(|| make_rect_init(scope, 0.0, 0.0, 100.0, 20.0))
        } else {
            make_rect_init(scope, 0.0, 0.0, 100.0, 20.0)
        };
        let (rx, ry, rw, rh) = rect_nums(scope, r_obj);
        let mut ix0 = rx.max(clip_x0);
        let mut iy0 = ry.max(clip_y0);
        let mut ix1 = (rx + rw).min(clip_x1);
        let mut iy1 = (ry + rh).min(clip_y1);
        if is_connected {
            if let Ok(to) = Local::<v8::Object>::try_from(target) {
                let target_fixed =
                    elem_overflow_clip_box(scope, global, to).is_some_and(|(pf, ..)| pf);
                if !target_fixed {
                    let pe_k = v8::String::new(scope, "parentElement").unwrap();
                    let mut cur = to
                        .get(scope, pe_k.into())
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    while let Some(anc) = cur {
                        if root_el.is_some_and(|r| anc.strict_equals(r.into()))
                            || (root_el.is_none()
                                && super::domcore_elem_box_d2::is_viewport_root(scope, anc))
                        {
                            break;
                        }
                        if let Some((anc_fixed, ox_c, oy_c, cx, cy, cw, ch)) =
                            elem_overflow_clip_box(scope, global, anc)
                        {
                            if ox_c {
                                ix0 = ix0.max(cx);
                                ix1 = ix1.min(cx + cw);
                            }
                            if oy_c {
                                iy0 = iy0.max(cy);
                                iy1 = iy1.min(cy + ch);
                            }
                            if anc_fixed {
                                break;
                            }
                        }
                        cur = anc
                            .get(scope, pe_k.into())
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    }
                }
            }
        }
        let overlaps = is_connected && ix0 <= ix1 && iy0 <= iy1;
        let iw = if overlaps { (ix1 - ix0).max(0.0) } else { 0.0 };
        let ih = if overlaps { (iy1 - iy0).max(0.0) } else { 0.0 };
        let area = rw * rh;
        let ratio = if !overlaps {
            0.0
        } else if area <= 0.0 {
            1.0
        } else {
            ((iw * ih) / area).clamp(0.0, 1.0)
        };
        let min_th = thresholds.first().copied().unwrap_or(0.0);
        let is_intersecting = if min_th > 0.0 {
            overlaps && ratio >= min_th
        } else {
            overlaps
        };
        if is_burst && !is_intersecting {
            continue;
        }
        let mut crossed = 0usize;
        if overlaps {
            for &th in &thresholds {
                if th == 0.0 || ratio >= th {
                    crossed += 1;
                }
            }
        }
        let key_str = format!("{}:{}", u8::from(is_intersecting), crossed);
        if changed_only
            && wm_get(scope, sent_wm, target)
                .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == key_str)
        {
            continue;
        }
        let kv: Local<v8::Value> = v8::String::new(scope, &key_str).unwrap().into();
        wm_set(scope, sent_wm, target, kv);

        let Some(entry) = object_create(scope, ep) else {
            continue;
        };
        let root_b = make_rect_init(scope, rb_x, rb_y, rb_w, rb_h);
        let root_ro = ro_rect(scope, global, root_b.into());
        let bcr_ro = ro_rect(scope, global, r_obj.into());
        let ir_init = if overlaps {
            make_rect_init(scope, ix0, iy0, iw, ih)
        } else {
            make_rect_init(scope, 0.0, 0.0, 0.0, 0.0)
        };
        let ir_ro = ro_rect(scope, global, ir_init.into());

        let vals = v8::Array::new(scope, 8);
        vals.set_index(scope, 0, now_time);
        vals.set_index(scope, 1, root_ro);
        vals.set_index(scope, 2, bcr_ro);
        vals.set_index(scope, 3, ir_ro);
        vals.set_index(scope, 4, v8::Boolean::new(scope, is_intersecting).into());
        vals.set_index(
            scope,
            5,
            v8::Boolean::new(scope, is_vis && is_intersecting).into(),
        );
        vals.set_index(scope, 6, v8::Number::new(scope, ratio).into());
        vals.set_index(scope, 7, target);
        wm_set(scope, eslots, entry.into(), vals.into());
        records.set_index(scope, rec_count, entry.into());
        rec_count += 1;
    }

    if rec_count == 0 {
        return;
    }
    if !is_initial {
        let _ = st.set(
            scope,
            fk.into(),
            v8::Integer::new_from_unsigned(scope, fires + 1).into(),
        );
    }
    let cbk = v8::String::new(scope, "callback").unwrap();
    if let Some(cb) = st
        .get(scope, cbk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        v8::tc_scope!(let tc, scope);
        if cb
            .call(tc, obs.into(), &[records.into(), obs.into()])
            .is_none()
        {
            if let Some(exc) = tc.exception() {
                let rk = v8::String::new(tc, "__diting_reportUncaughtError").unwrap();
                if let Some(rep) = global
                    .get(tc, rk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let _ = rep.call(tc, global.into(), &[exc]);
                }
            }
        }
    }
}

fn ensure_mo_wired(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    ctx_arr: Local<v8::Array>,
) {
    let Some(wired_wm) = ctx_arr
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let dk = v8::String::new(scope, "document").unwrap();
    let bk = v8::String::new(scope, "body").unwrap();
    let Some(body) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| d.get(scope, bk.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if wm_get(scope, wired_wm, body.into()).is_some_and(|v| !v.is_undefined()) {
        return;
    }
    let mok = v8::String::new(scope, "MutationObserver").unwrap();
    let Some(mo_ctor) = global
        .get(scope, mok.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(mo_cb) = v8::Function::builder_raw(cb_io_mo_cb)
        .data(ctx_arr.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    else {
        return;
    };
    v8::tc_scope!(let tc, scope);
    let Some(mo) = mo_ctor.new_instance(tc, &[mo_cb.into()]) else {
        return;
    };
    let opts = v8::Object::new(tc);
    let cl = v8::String::new(tc, "childList").unwrap();
    let sub = v8::String::new(tc, "subtree").unwrap();
    let t: Local<v8::Value> = v8::Boolean::new(tc, true).into();
    let _ = opts.set(tc, cl.into(), t);
    let _ = opts.set(tc, sub.into(), t);
    let _ = call_method(tc, mo, "observe", &[body.into(), opts.into()]);
    wm_set(tc, wired_wm, body.into(), t);
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_ioe_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let prefix = if args.is_construct_call() {
        Some("Failed to construct 'IntersectionObserverEntry'")
    } else {
        None
    };
    fail(scope, "Illegal constructor", prefix);
}

unsafe extern "C" fn cb_ioe_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(vals) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    if let Some(v) = vals.get_index(scope, idx) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_io_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    const PRE: &str = "Failed to construct 'IntersectionObserver'";
    if !require_new(scope, &args, PRE) || !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let cb = args.get(0);
    if !cb.is_function() {
        fail(scope, "parameter 1 is not of type 'Function'.", Some(PRE));
        return;
    }
    let Some(opt) = parse_optional_dict(scope, args.get(1), "IntersectionObserverInit", PRE) else {
        return;
    };
    let Some(ctx_arr) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (Some(slots_wm), Some(live_arr)) = (
        ctx_arr
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx_arr
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
    ) else {
        return;
    };
    let global = scope.get_current_context().global(scope);

    let mut delay = 0.0_f64;
    let mut root: Local<v8::Value> = v8::null(scope).into();
    let mut root_margin = "0px 0px 0px 0px".to_string();
    let mut scroll_margin = "0px 0px 0px 0px".to_string();
    let mut thresholds: Vec<f32> = vec![0.0];
    let mut track_visibility = false;

    if let Some(o) = opt {
        let rd = |k: &str| {
            format!("{PRE}: Failed to read the '{k}' property from 'IntersectionObserverInit'")
        };
        let k = v8::String::new(scope, "delay").unwrap();
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            let Some(n) = double(scope, v, &rd("delay")) else {
                return;
            };
            delay = n;
        }
        let k = v8::String::new(scope, "root").unwrap();
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_null_or_undefined() {
            if !is_instance_of_global(scope, global, v, "Element")
                && !is_instance_of_global(scope, global, v, "Document")
            {
                fail(
                    scope,
                    "The provided value is not of type '(Document or Element)'.",
                    Some(&rd("root")),
                );
                return;
            }
            root = v;
        }
        let k = v8::String::new(scope, "rootMargin").unwrap();
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            let Some(s) = dom_string(scope, v, &rd("rootMargin")) else {
                return;
            };
            let Some(m) = parse_margin(scope, &s, PRE) else {
                return;
            };
            root_margin = m;
        }
        let k = v8::String::new(scope, "scrollMargin").unwrap();
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            let Some(s) = dom_string(scope, v, &rd("scrollMargin")) else {
                return;
            };
            let Some(m) = parse_margin(scope, &s, PRE) else {
                return;
            };
            scroll_margin = m;
        }
        let k = v8::String::new(scope, "threshold").unwrap();
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            let raw_list: Vec<Local<v8::Value>> =
                if v.is_object() && !v.is_null() && !v.is_function() {
                    let is_iter = Local::<v8::Object>::try_from(v)
                        .ok()
                        .and_then(|vo| {
                            let sym = v8::Symbol::get_iterator(scope);
                            vo.get(scope, sym.into())
                        })
                        .is_some_and(|f| f.is_function());
                    if is_iter {
                        let ak = v8::String::new(scope, "Array").unwrap();
                        let Some(arr_ctor) = global
                            .get(scope, ak.into())
                            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                        else {
                            return;
                        };
                        let Some(from_v) = call_method(scope, arr_ctor, "from", &[v]) else {
                            return;
                        };
                        let Ok(a) = Local::<v8::Array>::try_from(from_v) else {
                            return;
                        };
                        let mut out = Vec::with_capacity(a.length() as usize);
                        for i in 0..a.length() {
                            if let Some(el) = a.get_index(scope, i) {
                                out.push(el);
                            }
                        }
                        out
                    } else {
                        vec![v]
                    }
                } else {
                    vec![v]
                };
            let tp = rd("threshold");
            let mut parsed = Vec::with_capacity(raw_list.len());
            for el in raw_list {
                let Some(n) = double(scope, el, &tp) else {
                    return;
                };
                if !(0.0..=1.0).contains(&n) {
                    throw_enumerable_range_error(
                        scope,
                        PRE,
                        "Threshold values must be numbers between 0 and 1",
                    );
                    return;
                }
                parsed.push(n as f32);
            }
            parsed.sort_by(|a, b| a.total_cmp(b));
            if parsed.is_empty() {
                parsed.push(0.0);
            }
            thresholds = parsed;
        }
        let k = v8::String::new(scope, "trackVisibility").unwrap();
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            track_visibility = boolean(scope, v);
        }
    }

    let Some(self_v) = reflect_construct(scope, global, "Object", &[], args.new_target()) else {
        return;
    };
    let Some(sent_wm) = new_weak_map(scope, global) else {
        return;
    };
    let ths_arr = v8::Array::new(scope, thresholds.len() as i32);
    for (i, &t) in thresholds.iter().enumerate() {
        ths_arr.set_index(scope, i as u32, v8::Number::new(scope, f64::from(t)).into());
    }
    let st = v8::Object::new(scope);
    let pairs: [(&str, Local<v8::Value>); 14] = [
        ("callback", cb),
        ("root", root),
        (
            "rootMargin",
            v8::String::new(scope, &root_margin).unwrap().into(),
        ),
        (
            "scrollMargin",
            v8::String::new(scope, &scroll_margin).unwrap().into(),
        ),
        ("thresholds", ths_arr.into()),
        ("delay", v8::Number::new(scope, delay).into()),
        (
            "trackVisibility",
            v8::Boolean::new(scope, track_visibility).into(),
        ),
        ("targets", v8::Set::new(scope).into()),
        ("pending", v8::Set::new(scope).into()),
        ("queued", v8::Boolean::new(scope, false).into()),
        ("burstScheduled", v8::Boolean::new(scope, false).into()),
        ("connected", v8::Boolean::new(scope, true).into()),
        ("fires", v8::Integer::new(scope, 0).into()),
        ("sent", sent_wm.into()),
    ];
    for (k, v) in pairs {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = st.set(scope, ks.into(), v);
    }
    wm_set(scope, slots_wm, self_v, st.into());
    let len = live_arr.length();
    live_arr.set_index(scope, len, self_v);
    rv.set(self_v);
}

unsafe extern "C" fn cb_io_prop_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let Some(&prop) = IO_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, prop).unwrap();
    let Some(val) = st.get(scope, k.into()) else {
        return;
    };
    if prop == "thresholds" {
        if let Ok(src) = Local::<v8::Array>::try_from(val) {
            let copy = v8::Array::new(scope, src.length() as i32);
            for i in 0..src.length() {
                if let Some(el) = src.get_index(scope, i) {
                    copy.set_index(scope, i, el);
                }
            }
            let global = scope.get_current_context().global(scope);
            let ok = v8::String::new(scope, "Object").unwrap();
            let frozen = global
                .get(scope, ok.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| call_method(scope, o, "freeze", &[copy.into()]))
                .unwrap_or_else(|| copy.into());
            rv.set(frozen);
            return;
        }
    }
    rv.set(val);
}

unsafe extern "C" fn cb_io_disconnect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(ctx_arr) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(slots_wm), Some(live_arr)) = (
        ctx_arr
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx_arr
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
    ) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let Some(st) =
        wm_get(scope, slots_wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let ck = v8::String::new(scope, "connected").unwrap();
    let _ = st.set(scope, ck.into(), v8::Boolean::new(scope, false).into());
    let tk = v8::String::new(scope, "targets").unwrap();
    if let Some(tset) = st
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        tset.clear();
    }
    let pk = v8::String::new(scope, "pending").unwrap();
    if let Some(pset) = st
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        pset.clear();
    }
    let qk = v8::String::new(scope, "queued").unwrap();
    let _ = st.set(scope, qk.into(), v8::Boolean::new(scope, false).into());
    let idx_v = call_method(scope, live_arr.into(), "indexOf", &[this.into()])
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if idx_v >= 0 {
        let iv: Local<v8::Value> = v8::Integer::new(scope, idx_v).into();
        let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        let _ = call_method(scope, live_arr.into(), "splice", &[iv, one]);
    }
}

unsafe extern "C" fn cb_io_fire_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Ok(arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(ctx_arr), Some(obs), Some(st)) = (
        arr.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        arr.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        arr.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let qk = v8::String::new(scope, "queued").unwrap();
    let _ = st.set(scope, qk.into(), v8::Boolean::new(scope, false).into());
    let ck = v8::String::new(scope, "connected").unwrap();
    if !st
        .get(scope, ck.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let pk = v8::String::new(scope, "pending").unwrap();
    let tk = v8::String::new(scope, "targets").unwrap();
    let (Some(pset), Some(tset)) = (
        st.get(scope, pk.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok()),
        st.get(scope, tk.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok()),
    ) else {
        return;
    };
    let parr = pset.as_array(scope);
    pset.clear();
    if parr.length() == 0 {
        return;
    }
    let mut batch = Vec::with_capacity(parr.length() as usize);
    for i in 0..parr.length() {
        if let Some(el) = parr.get_index(scope, i) {
            if tset.has(scope, el).unwrap_or(false) {
                batch.push(el);
            }
        }
    }
    if batch.is_empty() {
        return;
    }
    let global = scope.get_current_context().global(scope);
    fire_observer(scope, global, ctx_arr, obs, st, &batch, FireMode::Initial);
}

unsafe extern "C" fn cb_io_fire_burst(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Ok(arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(ctx_arr), Some(obs), Some(st)) = (
        arr.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        arr.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        arr.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let ck = v8::String::new(scope, "connected").unwrap();
    let tk = v8::String::new(scope, "targets").unwrap();
    if !st
        .get(scope, ck.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let Some(tset) = st
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let tarr = tset.as_array(scope);
    if tarr.length() == 0 {
        return;
    }
    let mut targets = Vec::with_capacity(tarr.length() as usize);
    for i in 0..tarr.length() {
        if let Some(el) = tarr.get_index(scope, i) {
            targets.push(el);
        }
    }
    let global = scope.get_current_context().global(scope);
    fire_observer(scope, global, ctx_arr, obs, st, &targets, FireMode::Burst);
}

unsafe extern "C" fn cb_io_refire_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Ok(ctx_arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    ctx_arr.set_index(scope, 5, v8::Boolean::new(scope, false).into());
    let (Some(slots_wm), Some(live_arr)) = (
        ctx_arr
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx_arr
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
    ) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let mut snapshot = Vec::with_capacity(live_arr.length() as usize);
    for i in 0..live_arr.length() {
        if let Some(obs) = live_arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            snapshot.push(obs);
        }
    }
    let ck = v8::String::new(scope, "connected").unwrap();
    let tk = v8::String::new(scope, "targets").unwrap();
    for obs in snapshot {
        let Some(st) =
            wm_get(scope, slots_wm, obs.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if !st
            .get(scope, ck.into())
            .is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let Some(tset) = st
            .get(scope, tk.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        else {
            continue;
        };
        let tarr = tset.as_array(scope);
        if tarr.length() == 0 {
            continue;
        }
        let mut targets = Vec::with_capacity(tarr.length() as usize);
        for i in 0..tarr.length() {
            if let Some(t) = tarr.get_index(scope, i) {
                targets.push(t);
            }
        }
        fire_observer(
            scope,
            global,
            ctx_arr,
            obs,
            st,
            &targets,
            FireMode::ChangedOnly,
        );
    }
}

unsafe extern "C" fn cb_io_mo_cb(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Ok(ctx_arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    if let (Some(slots_wm), Some(live_arr)) = (
        ctx_arr
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx_arr
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
    ) {
        let bmk = v8::String::new(scope, "burstMutated").unwrap();
        let tr: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        for i in 0..live_arr.length() {
            if let Some(obs) = live_arr.get_index(scope, i) {
                if let Some(st) =
                    wm_get(scope, slots_wm, obs).and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let _ = st.set(scope, bmk.into(), tr);
                }
            }
        }
    }
    schedule_io_refire(scope, ctx_arr);
}

fn schedule_io_refire(scope: &mut v8::PinScope<'_, '_>, ctx_arr: Local<v8::Array>) {
    if ctx_arr
        .get_index(scope, 5)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    ctx_arr.set_index(scope, 5, v8::Boolean::new(scope, true).into());
    if let Some(resolver) = v8::PromiseResolver::new(scope) {
        let _ = resolver.resolve(scope, v8::undefined(scope).into());
        if let Some(cb) = v8::Function::builder_raw(cb_io_refire_microtask)
            .data(ctx_arr.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let _ = resolver.get_promise(scope).then(scope, cb);
        }
    }
}

pub(crate) fn schedule_intersection_recheck(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let k = v8::String::new(scope, "__diting_io_ctx").unwrap();
    let sym = v8::Private::for_api(scope, Some(k));
    if let Some(ctx_arr) = global
        .get_private(scope, sym)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        schedule_io_refire(scope, ctx_arr);
    }
}

unsafe extern "C" fn cb_io_observe(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(ctx_arr) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(slots_wm) = ctx_arr
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let Some(st) =
        wm_get(scope, slots_wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'observe' on 'IntersectionObserver'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let el = args.get(0);
    if !is_instance_of_global(scope, global, el, "Element") {
        fail(scope, "parameter 1 is not of type 'Element'.", Some(PRE));
        return;
    }
    ensure_mo_wired(scope, global, ctx_arr);

    let ck = v8::String::new(scope, "connected").unwrap();
    let tk = v8::String::new(scope, "targets").unwrap();
    if !st
        .get(scope, ck.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let Some(tset) = st
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    if tset.has(scope, el).unwrap_or(false) {
        return;
    }
    let _ = tset.add(scope, el);
    let pk = v8::String::new(scope, "pending").unwrap();
    if let Some(pset) = st
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = pset.add(scope, el);
    }

    let payload = v8::Array::new(scope, 3);
    payload.set_index(scope, 0, ctx_arr.into());
    payload.set_index(scope, 1, this.into());
    payload.set_index(scope, 2, st.into());

    let qk = v8::String::new(scope, "queued").unwrap();
    let already_queued = st
        .get(scope, qk.into())
        .is_some_and(|v| v.boolean_value(scope));
    if !already_queued {
        let _ = st.set(scope, qk.into(), v8::Boolean::new(scope, true).into());
        if let Some(resolver) = v8::PromiseResolver::new(scope) {
            let _ = resolver.resolve(scope, v8::undefined(scope).into());
            if let Some(cb) = v8::Function::builder_raw(cb_io_fire_microtask)
                .data(payload.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                let _ = resolver.get_promise(scope).then(scope, cb);
            }
        }
    }

    let bsk = v8::String::new(scope, "burstScheduled").unwrap();
    let burst_scheduled = st
        .get(scope, bsk.into())
        .is_some_and(|v| v.boolean_value(scope));
    if !burst_scheduled {
        let _ = st.set(scope, bsk.into(), v8::Boolean::new(scope, true).into());
        for delay in [120, 500] {
            if let Some(cb) = v8::Function::builder_raw(cb_io_fire_burst)
                .data(payload.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                let dv: Local<v8::Value> = v8::Integer::new(scope, delay).into();
                let _ = call_method(scope, global, "setTimeout", &[cb.into(), dv]);
            }
        }
    }
}

unsafe extern "C" fn cb_io_take_records(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    if wm_get(scope, wm, args.this().into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_none()
    {
        illegal_invocation(scope);
        return;
    }
    rv.set(v8::Array::new(scope, 0).into());
}

unsafe extern "C" fn cb_io_unobserve(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'unobserve' on 'IntersectionObserver'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let el = args.get(0);
    if !is_instance_of_global(scope, global, el, "Element") {
        fail(scope, "parameter 1 is not of type 'Element'.", Some(PRE));
        return;
    }
    let tk = v8::String::new(scope, "targets").unwrap();
    if let Some(tset) = st
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = tset.delete(scope, el);
    }
    let pk = v8::String::new(scope, "pending").unwrap();
    if let Some(pset) = st
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = pset.delete(scope, el);
    }
    let sk = v8::String::new(scope, "sent").unwrap();
    if let Some(sent_wm) = st
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, sent_wm, "delete", &[el]);
    }
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub fn install_intersection_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let (Some(slots_wm), Some(eslots_wm), Some(wired_wm)) = (
        new_weak_map(scope, global),
        new_weak_map(scope, global),
        new_weak_map(scope, global),
    ) else {
        return;
    };

    // IntersectionObserverEntry
    let Some((e_ctor, ep)) = build_iface(
        scope,
        global,
        "IntersectionObserverEntry",
        0,
        cb_ioe_illegal_ctor,
        None,
    ) else {
        return;
    };
    for (i, &m) in IOE_PROPS.iter().enumerate() {
        let p = v8::Array::new(scope, 2);
        p.set_index(scope, 0, eslots_wm.into());
        p.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
        let sl = alloc_patch_slot(scope, global, p.into());
        if let Some(gf) = make_native_fn(scope, cb_ioe_get, &format!("get {m}"), 0, Some(sl)) {
            let fk: Local<Name> = v8::String::new(scope, m).unwrap().into();
            define_accessor(scope, &h, ep, fk, Some(gf), None, true, true);
        }
    }
    seal_iface(scope, e_ctor, ep);

    // Shared context array: [slots_wm, live_arr, ep, eslots_wm, wired_wm, pending_bool]
    let ctx_arr = v8::Array::new(scope, 6);
    ctx_arr.set_index(scope, 0, slots_wm.into());
    ctx_arr.set_index(scope, 1, v8::Array::new(scope, 0).into());
    ctx_arr.set_index(scope, 2, ep.into());
    ctx_arr.set_index(scope, 3, eslots_wm.into());
    ctx_arr.set_index(scope, 4, wired_wm.into());
    ctx_arr.set_index(scope, 5, v8::Boolean::new(scope, false).into());
    let io_priv_k = v8::String::new(scope, "__diting_io_ctx").unwrap();
    let io_priv_sym = v8::Private::for_api(scope, Some(io_priv_k));
    let _ = global.set_private(scope, io_priv_sym, ctx_arr.into());
    let ctx_slot = alloc_patch_slot(scope, global, ctx_arr.into());
    let slots_slot = alloc_patch_slot(scope, global, slots_wm.into());

    // IntersectionObserver
    if let Some((ctor, ip)) = build_iface(
        scope,
        global,
        "IntersectionObserver",
        1,
        cb_io_ctor,
        Some(ctx_slot),
    ) {
        for (i, &prop) in IO_PROPS.iter().enumerate() {
            let p = v8::Array::new(scope, 2);
            p.set_index(scope, 0, slots_wm.into());
            p.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
            let sl = alloc_patch_slot(scope, global, p.into());
            if let Some(gf) =
                make_native_fn(scope, cb_io_prop_get, &format!("get {prop}"), 0, Some(sl))
            {
                let fk: Local<Name> = v8::String::new(scope, prop).unwrap().into();
                define_accessor(scope, &h, ip, fk, Some(gf), None, true, true);
            }
        }
        define_method_on(scope, ip, "disconnect", 0, cb_io_disconnect, Some(ctx_slot));
        define_method_on(scope, ip, "observe", 1, cb_io_observe, Some(ctx_slot));
        define_method_on(
            scope,
            ip,
            "takeRecords",
            0,
            cb_io_take_records,
            Some(slots_slot),
        );
        define_method_on(scope, ip, "unobserve", 1, cb_io_unobserve, Some(slots_slot));
        seal_iface(scope, ctor, ip);
    }
}
