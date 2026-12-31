//! Native WebIDL `IntersectionObserver` & `IntersectionObserverEntry` (Phase C3b).
//! Replaces `platform/intersection.impl.js`.

use super::intersection_geom::{
    evaluate_target_intersection, make_rect_init, parse_io_init, ro_rect,
};
use super::intersection_root::{
    IoBatchGroupKey, IoBatchPlan, RootClipContext, build_root_clip_context,
    build_root_clip_context_header, plan_intersection_batch, run_intersection_batch_plan,
};
use crate::webidl::core::convert::{fail, illegal_invocation};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_map, as_obj, as_set, idx_arr, idx_bool, idx_f64, idx_obj, idx_str, istr,
    priv_get_arr, prop_obj, webidl_cb,
};
use crate::webidl::core::value_families::{
    build_iface, call_method, define_method_on, is_instance_of_global, object_create,
    parse_optional_dict, reflect_construct, require_args, require_new, seal_iface,
};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{define_accessor, make_native_fn};
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use v8::{Local, Name};

#[path = "observer_cache.rs"]
pub(crate) mod observer_cache;
pub(crate) use observer_cache::{
    IoPassCache, box_reflect_rect, matched_box_reflect, svg_elem_vp_rect,
};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_ioe_illegal_ctor, cb_ioe_get, cb_io_ctor, cb_io_prop_get, cb_io_disconnect,
    cb_io_observe, cb_io_take_records, cb_io_unobserve, cb_io_fire_burst,
    cb_io_mo_cb,
);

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum FireMode {
    Initial,
    ChangedOnly,
    /// Single-pass combined initial + change evaluation when an observer has
    /// both newly observed pending targets and stale pre-existing targets.
    All,
}

fn io_priv<'s>(scope: &mut v8::PinScope<'s, '_>, name: &'static [u8]) -> Local<'s, v8::Private> {
    let k = istr(scope, name);
    v8::Private::for_api(scope, Some(k))
}

fn get_io_st<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obs: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = io_priv(scope, b"diting:io_st");
    obs.get_private(scope, pk).and_then(as_obj)
}

fn set_io_st(
    scope: &mut v8::PinScope<'_, '_>,
    obs: Local<'_, v8::Value>,
    st: Local<'_, v8::Object>,
) {
    if let Some(o) = as_obj(obs) {
        let pk = io_priv(scope, b"diting:io_st");
        let _ = o.set_private(scope, pk, st.into());
    }
}

fn st_str(scope: &mut v8::PinScope<'_, '_>, obj: Local<v8::Object>, key: &'static [u8]) -> String {
    let k = istr(scope, key);
    obj.get(scope, k.into())
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn set_st_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    key: &'static [u8],
    val: &str,
) {
    let k = istr(scope, key);
    let v = v8::String::new(scope, val).unwrap();
    let _ = obj.set(scope, k.into(), v.into());
}

fn resolve_io_now<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    slot: &mut Option<(Local<'s, v8::Value>, f64)>,
) -> (Local<'s, v8::Value>, f64) {
    if let Some(pair) = *slot {
        return pair;
    }
    let pk = istr(scope, b"performance");
    let owk = istr(scope, b"ownerWin");
    let perf_obj = st
        .get(scope, owk.into())
        .and_then(as_obj)
        .and_then(|w| w.get(scope, pk.into()))
        .and_then(as_obj)
        .or_else(|| global.get(scope, pk.into()).and_then(as_obj));
    let now_time = perf_obj
        .and_then(|p| call_method(scope, p, "now", &[]))
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let now_ms = now_time.number_value(scope).unwrap_or(0.0);
    *slot = Some((now_time, now_ms));
    (now_time, now_ms)
}

struct EvalOutcome<'s> {
    records: Option<Local<'s, v8::Array>>,
    deferred_by_delay: bool,
    saw_iframe: bool,
}

#[inline]
fn make_dom_rect_ro<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rect_ctor: Option<Local<'_, v8::Function>>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> Local<'s, v8::Value> {
    if let Some(ctor) = rect_ctor {
        let xv: Local<v8::Value> = v8::Number::new(scope, x).into();
        let yv: Local<v8::Value> = v8::Number::new(scope, y).into();
        let wv: Local<v8::Value> = v8::Number::new(scope, w).into();
        let hv: Local<v8::Value> = v8::Number::new(scope, h).into();
        if let Some(inst) = ctor.new_instance(scope, &[xv, yv, wv, hv]) {
            return inst.into();
        }
    }
    let init = make_rect_init(scope, x, y, w, h);
    ro_rect(scope, global, init.into())
}

#[allow(clippy::too_many_arguments)]
fn evaluate_observer_with_ctx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx_arr: Local<'_, v8::Array>,
    obs: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    targets: &[Local<'_, v8::Value>],
    mode: FireMode,
    root_ctx: &RootClipContext<'_>,
    rect_ctor: Option<Local<'_, v8::Function>>,
    pass_cache: &mut IoPassCache,
) -> EvalOutcome<'s> {
    let mut outcome = EvalOutcome {
        records: None,
        deferred_by_delay: false,
        saw_iframe: false,
    };
    let is_initial = mode == FireMode::Initial;
    let ck = istr(scope, b"connected");
    if !st
        .get(scope, ck.into())
        .is_some_and(|v| v.boolean_value(scope))
        || targets.is_empty()
    {
        return outcome;
    }
    let fk = istr(scope, b"fires");
    let fires = st
        .get(scope, fk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if mode == FireMode::ChangedOnly && fires >= MAX_FIRES {
        return outcome;
    }
    let Some(ep) = idx_obj(scope, ctx_arr, 1) else {
        return outcome;
    };
    let sk = istr(scope, b"sent");
    let Some(sent_map) = st.get(scope, sk.into()).and_then(as_map) else {
        return outcome;
    };

    if is_initial
        && targets
            .iter()
            .all(|&target| sent_map.get(scope, target).is_some_and(|v| v.is_int32()))
    {
        return outcome;
    }

    let mut thresholds: Vec<f64> = Vec::new();
    let thk = istr(scope, b"thresholds");
    if let Some(th_arr) = st.get(scope, thk.into()).and_then(as_arr) {
        thresholds.reserve(th_arr.length() as usize);
        for i in 0..th_arr.length() {
            if let Some(n) = idx_f64(scope, th_arr, i) {
                thresholds.push(n);
            }
        }
    }
    if thresholds.is_empty() {
        thresholds.push(0.0);
    }

    let records = v8::Array::new(scope, 0);
    let mut rec_count = 0u32;

    let tvk = istr(scope, b"trackVisibility");
    let is_vis = st
        .get(scope, tvk.into())
        .is_some_and(|v| v.boolean_value(scope));
    let dk = istr(scope, b"delay");
    let delay_ms = st
        .get(scope, dk.into())
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    let ltk = istr(scope, b"lastTimes");
    let last_times_map = st.get(scope, ltk.into()).and_then(as_map);
    let pend_k = istr(scope, b"pending");
    let pend_set = st.get(scope, pend_k.into()).and_then(as_set);
    let conn_k = istr(scope, b"isConnected");
    let pk_ioe = io_priv(scope, b"diting:ioe_vals");
    let mut min_wait_ms: Option<f64> = None;
    let mut cached_now: Option<(Local<v8::Value>, f64)> = None;
    let top_doc_cached = crate::dom_wrapper::cached_main_doc_fast(scope)
        .or_else(|| prop_obj(scope, global, "document"));

    for &target in targets {
        if scope.is_execution_terminating() {
            return outcome;
        }
        let Some(to) = as_obj(target) else {
            continue;
        };
        let prev_key = sent_map
            .get(scope, target)
            .filter(|v| v.is_int32())
            .and_then(|v| v.int32_value(scope));
        if is_initial && prev_key.is_some() {
            continue;
        }
        if mode == FireMode::All && prev_key.is_some() && fires >= MAX_FIRES {
            continue;
        }
        let tg = evaluate_target_intersection(scope, global, root_ctx, to, pass_cache);
        if tg.used_iframe {
            outcome.saw_iframe = true;
        }
        if !tg.active && prev_key.is_none() {
            // W3C IO §3.2.8 & issue #456/#457: skip initial notification when the
            // target is disconnected in the same document or in an inactive/frameless
            // document (defaultView === null, e.g. createHTMLDocument). A detached
            // target in a separate active browsing context (e.g. window.open() popup)
            // still emits an initial non-intersecting entry per Chrome / WPT.
            let is_conn = to
                .get(scope, conn_k.into())
                .is_some_and(|v| v.boolean_value(scope));
            let is_explicit_root = !matches!(
                root_ctx.root_kind,
                super::intersection_root::RootKind::Implicit
            );
            let target_doc = super::intersection_proj::doc_of_node(scope, to);
            let target_has_active_view = target_doc
                .and_then(|d| prop_obj(scope, d, "defaultView"))
                .is_some();
            let in_other_active_doc = target_has_active_view
                && target_doc
                    .zip(top_doc_cached)
                    .is_some_and(|(td, topd)| !td.strict_equals(topd.into()));
            if (!is_conn && !in_other_active_doc) || (!is_explicit_root && !target_has_active_view)
            {
                continue;
            }
        }
        let min_th = thresholds.first().copied().unwrap_or(0.0);
        let is_intersecting = if !tg.active {
            false
        } else if min_th > 0.0 {
            tg.overlaps && tg.ratio >= min_th
        } else {
            tg.overlaps
        };
        let mut crossed = 0usize;
        if tg.active && tg.overlaps {
            for &th in &thresholds {
                if th == 0.0 || tg.ratio >= th {
                    crossed += 1;
                }
            }
        }
        let target_visible = if is_vis && is_intersecting {
            super::intersection_proj::evaluate_target_visibility(
                scope, global, to, tg.ix0, tg.iy0, tg.iw, tg.ih,
            )
        } else {
            false
        };
        let state_key: i32 = ((crossed.min((i32::MAX >> 2) as usize) as i32) << 2)
            | (i32::from(is_intersecting) << 1)
            | i32::from(target_visible);
        if !is_initial && prev_key == Some(state_key) {
            continue;
        }
        if !is_initial
            && delay_ms > 0.0
            && prev_key.is_some()
            && let Some(lt_map) = last_times_map
            && let Some(prev_t) = lt_map
                .get(scope, target)
                .and_then(|v| v.number_value(scope))
        {
            let (_, now_ms) = resolve_io_now(scope, global, st, &mut cached_now);
            let elapsed = now_ms - prev_t;
            if elapsed < delay_ms {
                let rem = (delay_ms - elapsed).max(1.0);
                min_wait_ms = Some(min_wait_ms.map_or(rem, |m| m.min(rem)));
                continue;
            }
        }
        let (now_time, _) = resolve_io_now(scope, global, st, &mut cached_now);
        let kv: Local<v8::Value> = v8::Integer::new(scope, state_key).into();
        let _ = sent_map.set(scope, target, kv);
        if let Some(lt_map) = last_times_map {
            let _ = lt_map.set(scope, target, now_time);
        }
        if let Some(ps) = pend_set {
            let _ = ps.delete(scope, target);
        }

        let Some(entry) = object_create(scope, ep) else {
            continue;
        };
        let root_ro: Local<v8::Value> = if tg.null_root_bounds {
            v8::null(scope).into()
        } else if tg.active && !tg.zero_root_bounds {
            make_dom_rect_ro(
                scope,
                global,
                rect_ctor,
                root_ctx.rb_x0,
                root_ctx.rb_y0,
                (root_ctx.rb_x1 - root_ctx.rb_x0).max(0.0),
                (root_ctx.rb_y1 - root_ctx.rb_y0).max(0.0),
            )
        } else {
            make_dom_rect_ro(scope, global, rect_ctor, 0.0, 0.0, 0.0, 0.0)
        };
        let bcr_ro = if tg.active {
            make_dom_rect_ro(scope, global, rect_ctor, tg.rx, tg.ry, tg.rw, tg.rh)
        } else {
            make_dom_rect_ro(scope, global, rect_ctor, 0.0, 0.0, 0.0, 0.0)
        };
        let ir_ro = if tg.active && tg.overlaps {
            make_dom_rect_ro(scope, global, rect_ctor, tg.ix0, tg.iy0, tg.iw, tg.ih)
        } else {
            make_dom_rect_ro(scope, global, rect_ctor, 0.0, 0.0, 0.0, 0.0)
        };

        let vals = v8::Array::new(scope, 8);
        vals.set_index(scope, 0, now_time);
        vals.set_index(scope, 1, root_ro);
        vals.set_index(scope, 2, bcr_ro);
        vals.set_index(scope, 3, ir_ro);
        vals.set_index(scope, 4, v8::Boolean::new(scope, is_intersecting).into());
        vals.set_index(scope, 5, v8::Boolean::new(scope, target_visible).into());
        vals.set_index(scope, 6, v8::Number::new(scope, tg.ratio).into());
        vals.set_index(scope, 7, target);
        let _ = entry.set_private(scope, pk_ioe, vals.into());
        records.set_index(scope, rec_count, entry.into());
        rec_count += 1;
    }

    if let Some(wait_ms) = min_wait_ms {
        outcome.deferred_by_delay = true;
        let bk = istr(scope, b"burstScheduled");
        let already = st
            .get(scope, bk.into())
            .is_some_and(|v| v.boolean_value(scope));
        if !already {
            let _ = st.set(scope, bk.into(), v8::Boolean::new(scope, true).into());
            ctx_arr.set_index(scope, 6, v8::Boolean::new(scope, true).into());
            let payload = v8::Array::new(scope, 3);
            payload.set_index(scope, 0, ctx_arr.into());
            payload.set_index(scope, 1, obs.into());
            payload.set_index(scope, 2, st.into());
            if let Some(cb) = v8::Function::builder_raw(cb_io_fire_burst)
                .data(payload.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                let stk = istr(scope, b"setTimeout");
                if let Some(st_fn) = global.get(scope, stk.into()).and_then(as_fn) {
                    let ms_v = v8::Number::new(scope, wait_ms.ceil() + 2.0);
                    let _ = st_fn.call(scope, global.into(), &[cb.into(), ms_v.into()]);
                }
            }
        }
    }

    if rec_count > 0 {
        if !is_initial {
            let _ = st.set(
                scope,
                fk.into(),
                v8::Integer::new_from_unsigned(scope, fires + 1).into(),
            );
        }
        outcome.records = Some(records);
    }
    outcome
}

fn invoke_io_callback(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    obs: Local<v8::Object>,
    st: Local<v8::Object>,
    records: Local<v8::Array>,
) -> bool {
    let cbk = istr(scope, b"callback");
    let Some(cb) = st.get(scope, cbk.into()).and_then(as_fn) else {
        return false;
    };
    let cb_win = crate::webidl::iframe::iframe_context::object_iframe_win(scope, global, cb.into());
    let is_xo =
        cb_win.is_some_and(|w| crate::webidl::iframe::iframe_context::is_win_xo_or_sb(scope, w));
    let next_incumbent: Local<v8::Value> = cb_win
        .map(Into::into)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let saved =
        crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, next_incumbent);
    let uncaught = {
        let _xo_guard = crate::realm_state::enter_xo_child_guard(scope, is_xo);
        v8::tc_scope!(let tc, scope);
        if cb
            .call(tc, obs.into(), &[records.into(), obs.into()])
            .is_none()
        {
            tc.exception().map(|exc| {
                let g = v8::Global::new(tc, exc);
                diting_runtime::tc_reset_safe!(tc);
                g
            })
        } else {
            None
        }
    };
    crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, saved);
    if let Some(exc_g) = uncaught {
        let exc = Local::new(scope, exc_g);
        if let Some(child_win) = cb_win {
            crate::webidl::iframe::iframe_scripts::report_iframe_uncaught_error(
                scope, global, child_win, exc,
            );
        } else {
            let _ = crate::webidl::core::v8_util::priv_call(
                scope,
                global,
                b"diting#g:reportUncaughtError",
                &[exc],
            );
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn fire_observer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    ctx_arr: Local<v8::Array>,
    obs: Local<v8::Object>,
    st: Local<v8::Object>,
    targets: &[Local<v8::Value>],
    mode: FireMode,
    pass_cache: &mut IoPassCache,
) {
    let root_ctx = build_root_clip_context(scope, global, st, targets, pass_cache);
    let dk = istr(scope, b"DOMRectReadOnly");
    let rect_ctor = global.get(scope, dk.into()).and_then(as_fn);
    let ev = evaluate_observer_with_ctx(
        scope, global, ctx_arr, obs, st, targets, mode, &root_ctx, rect_ctor, pass_cache,
    );
    if let Some(recs) = ev.records {
        let _ = invoke_io_callback(scope, global, obs, st, recs);
    }
}

fn wire_io_mo_on_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    ctx_arr: Local<v8::Array>,
    doc: Local<v8::Object>,
) {
    let dek = istr(scope, b"documentElement");
    let bk = istr(scope, b"body");
    let Some(root_node) = doc
        .get(scope, dek.into())
        .and_then(as_obj)
        .or_else(|| doc.get(scope, bk.into()).and_then(as_obj))
    else {
        return;
    };
    let root_raw =
        crate::webidl::core::dispatch::unwrap_platform_proxy(scope, root_node).unwrap_or(root_node);
    let pk_wired = io_priv(scope, b"diting:io_wired");
    if root_raw
        .get_private(scope, pk_wired)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let mok = istr(scope, b"MutationObserver");
    let Some(mo_ctor) = global.get(scope, mok.into()).and_then(as_fn) else {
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
    crate::webidl::perf::history_mo::mo_mark_signal_only(tc, mo);
    let opts = v8::Object::new(tc);
    let cl = istr(tc, b"childList");
    let at = istr(tc, b"attributes");
    let sub = istr(tc, b"subtree");
    let t: Local<v8::Value> = v8::Boolean::new(tc, true).into();
    let _ = opts.set(tc, cl.into(), t);
    let _ = opts.set(tc, at.into(), t);
    let _ = opts.set(tc, sub.into(), t);
    let _ = call_method(tc, mo, "observe", &[root_node.into(), opts.into()]);
    let pk_w = io_priv(tc, b"diting:io_wired");
    let _ = root_raw.set_private(tc, pk_w, mo.into());
}

fn ensure_mo_wired(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    ctx_arr: Local<v8::Array>,
    target_opt: Option<Local<v8::Object>>,
) {
    let dk = istr(scope, b"document");
    if let Some(doc) = global.get(scope, dk.into()).and_then(as_obj) {
        wire_io_mo_on_doc(scope, global, ctx_arr, doc);
    }
    if let Some(target) = target_opt {
        let odk = istr(scope, b"ownerDocument");
        if let Some(tdoc) = target.get(scope, odk.into()).and_then(as_obj) {
            wire_io_mo_on_doc(scope, global, ctx_arr, tdoc);
        }
    }
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_ioe_illegal_ctor(scope, args) {
    let prefix = if args.is_construct_call() {
        Some("Failed to construct 'IntersectionObserverEntry'")
    } else {
        None
    };
    fail(scope, "Illegal constructor", prefix);
});

webidl_cb!(fn cb_ioe_get(scope, args, mut rv) {
    let idx = args.data().uint32_value(scope).unwrap_or(u32::MAX);
    let pk = io_priv(scope, b"diting:ioe_vals");
    let Some(vals) = args.this().get_private(scope, pk).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    rv_opt(&mut rv, vals.get_index(scope, idx));
});

webidl_cb!(fn cb_io_ctor(scope, args, mut rv) -> Option<()> {
    const PRE: &str = "Failed to construct 'IntersectionObserver'";
    if !require_new(scope, &args, PRE) || !require_args(scope, args.length(), 1, PRE) {
        return None;
    }
    let cb = args.get(0);
    if !cb.is_function() {
        fail(scope, "parameter 1 is not of type 'Function'.", Some(PRE));
        return None;
    }
    let opt = parse_optional_dict(scope, args.get(1), "IntersectionObserverInit", PRE)?;
    let global = scope.get_current_context().global(scope);
    let ctx_arr = priv_get_arr(scope, global, b"diting#g:io_ctx")?;
    let live_arr = idx_arr(scope, ctx_arr, 0)?;
    let global = scope.get_current_context().global(scope);

    let init = parse_io_init(scope, global, opt, PRE)?;
    let delay = init.delay;
    let root = init.root;
    let root_margin = init.root_margin;
    let scroll_margin = init.scroll_margin;
    let thresholds = init.thresholds;
    let track_visibility = init.track_visibility;

    let self_v = reflect_construct(scope, global, "Object", &[], args.new_target())?;
    let sent_map = v8::Map::new(scope);
    let last_times_map = v8::Map::new(scope);
    let ths_arr = v8::Array::new(scope, thresholds.len() as i32);
    for (i, &t) in thresholds.iter().enumerate() {
        ths_arr.set_index(scope, i as u32, v8::Number::new(scope, f64::from(t)).into());
    }
    let root_in_other_doc =
        as_obj(root).is_some_and(|ro| observer_cache::is_node_in_other_doc(scope, global, ro));
    let owner_win_v: Local<v8::Value> =
        crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
            .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global))
            .map(Into::into)
            .unwrap_or_else(|| v8::null(scope).into());
    let st = v8::Object::new(scope);
    let pairs: [(&str, Local<v8::Value>); 18] = [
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
        ("sent", sent_map.into()),
        ("lastTimes", last_times_map.into()),
        ("lastStamp", v8::String::empty(scope).into()),
        (
            "hasIframeTarget",
            v8::Boolean::new(scope, root_in_other_doc).into(),
        ),
        ("ownerWin", owner_win_v),
    ];
    for (k, v) in pairs {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = st.set(scope, ks.into(), v);
    }
    set_io_st(scope, self_v, st);
    let len = live_arr.length();
    live_arr.set_index(scope, len, self_v);
    rv.set(self_v);
});

webidl_cb!(fn cb_io_prop_get(scope, args, mut rv) {
    let idx = args.data().uint32_value(scope).unwrap_or(u32::MAX) as usize;
    let Some(&prop) = IO_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = get_io_st(scope, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, prop).unwrap();
    let Some(val) = st.get(scope, k.into()) else {
        return;
    };
    if prop == "thresholds"
        && let Some(src) = as_arr(val) {
            let copy = v8::Array::new(scope, src.length() as i32);
            for i in 0..src.length() {
                if let Some(el) = src.get_index(scope, i) {
                    copy.set_index(scope, i, el);
                }
            }
            let global = scope.get_current_context().global(scope);
            let ok = istr(scope, b"Object");
            let frozen = global
                .get(scope, ok.into())
                .and_then(as_obj)
                .and_then(|o| call_method(scope, o, "freeze", &[copy.into()]))
                .unwrap_or_else(|| copy.into());
            rv.set(frozen);
            return;
        }
    rv.set(val);
});

webidl_cb!(fn cb_io_disconnect(scope, args) {
    let global = scope.get_current_context().global(scope);
    let Some(ctx_arr) = priv_get_arr(scope, global, b"diting#g:io_ctx") else {
        illegal_invocation(scope);
        return;
    };
    let Some(live_arr) = idx_arr(scope, ctx_arr, 0) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let Some(st) = get_io_st(scope, this) else {
        illegal_invocation(scope);
        return;
    };
    let ck = istr(scope, b"connected");
    let _ = st.set(scope, ck.into(), v8::Boolean::new(scope, false).into());
    let tk = istr(scope, b"targets");
    if let Some(tset) = st.get(scope, tk.into()).and_then(as_set) {
        tset.clear();
    }
    let pk = istr(scope, b"pending");
    if let Some(pset) = st.get(scope, pk.into()).and_then(as_set) {
        pset.clear();
    }
    let sk = istr(scope, b"sent");
    if let Some(sent_map) = st.get(scope, sk.into()).and_then(as_map) {
        sent_map.clear();
    }
    let ltk = istr(scope, b"lastTimes");
    if let Some(lt_map) = st.get(scope, ltk.into()).and_then(as_map) {
        lt_map.clear();
    }
    let qk = istr(scope, b"queued");
    let _ = st.set(scope, qk.into(), v8::Boolean::new(scope, false).into());
    let hit_k = istr(scope, b"hasIframeTarget");
    let _ = st.set(scope, hit_k.into(), v8::Boolean::new(scope, false).into());
    let idx_v = call_method(scope, live_arr.into(), "indexOf", &[this.into()])
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if idx_v >= 0 {
        let iv: Local<v8::Value> = v8::Integer::new(scope, idx_v).into();
        let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        let _ = call_method(scope, live_arr.into(), "splice", &[iv, one]);
    }
});

/// Fast check for whether this realm currently has any live `IntersectionObserver`.
pub(crate) fn has_active_observers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    priv_get_arr(scope, global, b"diting#g:io_ctx")
        .and_then(|ctx| idx_arr(scope, ctx, 0))
        .is_some_and(|live| live.length() > 0)
}

/// W3C Intersection Observer §3.2 ("Update intersection observations steps"):
/// runs inside the HTML "Update the rendering" step (`cb_raf_frame`) strictly
/// AFTER `ResizeObserver` notifications so observer ordering matches spec.
///
/// Two-phase compute-all-then-deliver-all architecture:
/// - O(1) clean-frame exit when no targets are pending/deferred and the unified
///   main+iframe geometry stamp matches `last_clean`.
/// - Phase 1 evaluates all dirty observers against a single frame layout
///   snapshot, coalescing `compute_intersection_batch` calls across observers
///   sharing the same root space/bounds/margins (at most 1 iframe layout pass
///   per frame even with dozens of NuxtLink/Vue observers).
/// - Phase 2 delivers all queued callbacks in registration order; post-callback
///   DOM/style mutations are picked up cleanly on the next frame.
pub(crate) fn deliver_intersection_observations_on_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if scope.is_execution_terminating() {
        return;
    }
    let Some(ctx_arr) = priv_get_arr(scope, global, b"diting#g:io_ctx") else {
        return;
    };
    let Some(live_arr) = idx_arr(scope, ctx_arr, 0) else {
        return;
    };
    let refire_due = idx_bool(scope, ctx_arr, 2);
    ctx_arr.set_index(scope, 2, v8::Boolean::new(scope, false).into());
    let live_len = live_arr.length();
    if live_len == 0 {
        ctx_arr.set_index(scope, 5, v8::Boolean::new(scope, false).into());
        ctx_arr.set_index(scope, 6, v8::Boolean::new(scope, false).into());
        return;
    }

    let has_pending = idx_bool(scope, ctx_arr, 5);
    let has_deferred = idx_bool(scope, ctx_arr, 6);
    let stamp_start = observer_cache::current_io_stamp(scope, global);
    if !has_pending
        && !has_deferred
        && !stamp_start.is_empty()
        && idx_str(scope, ctx_arr, 3).as_deref() == Some(stamp_start.as_str())
    {
        return;
    }

    let ck = istr(scope, b"connected");
    let tk = istr(scope, b"targets");
    let pk = istr(scope, b"pending");
    let qk = istr(scope, b"queued");
    let hit_k = istr(scope, b"hasIframeTarget");
    let bk = istr(scope, b"burstScheduled");
    let dk = istr(scope, b"DOMRectReadOnly");

    struct PlannedEval<'s> {
        obs: Local<'s, v8::Object>,
        st: Local<'s, v8::Object>,
        mode: FireMode,
        targets: Vec<Local<'s, v8::Value>>,
        evaluated_all: bool,
        root_ctx: Option<RootClipContext<'s>>,
    }

    let mut cur_refire = refire_due;
    let mut cur_stamp = stamp_start;

    for pass in 0..2 {
        let cur_live_len = live_arr.length();
        if cur_live_len == 0 {
            ctx_arr.set_index(scope, 5, v8::Boolean::new(scope, false).into());
            ctx_arr.set_index(scope, 6, v8::Boolean::new(scope, false).into());
            return;
        }
        // Clear `has_pending` before Phase 1 drains pending sets so any `observe()`
        // called inside a Phase 2 callback re-arms `ctx_arr[5] = true` for next frame.
        ctx_arr.set_index(scope, 5, v8::Boolean::new(scope, false).into());

        // Phase 1a: snapshot live observers and classify which ones need evaluation.
        let mut planned: Vec<PlannedEval<'_>> = Vec::with_capacity(cur_live_len as usize);
        let mut any_deferred = false;
        let mut any_changed_check = false;
        let mut any_iframe_obs = false;
        for i in 0..cur_live_len {
            let Some(obs) = idx_obj(scope, live_arr, i) else {
                continue;
            };
            let Some(st) = get_io_st(scope, obs) else {
                continue;
            };
            let _ = st.set(scope, qk.into(), v8::Boolean::new(scope, false).into());
            if !st
                .get(scope, ck.into())
                .is_some_and(|v| v.boolean_value(scope))
            {
                continue;
            }
            let Some(tset) = st.get(scope, tk.into()).and_then(as_set) else {
                continue;
            };
            let has_iframe = st
                .get(scope, hit_k.into())
                .is_some_and(|v| v.boolean_value(scope));
            if has_iframe {
                any_iframe_obs = true;
            }
            let burst_sched = st
                .get(scope, bk.into())
                .is_some_and(|v| v.boolean_value(scope));
            if burst_sched {
                any_deferred = true;
            }
            let pset_opt = st.get(scope, pk.into()).and_then(as_set);
            let has_pend_items = pset_opt.is_some_and(|ps| ps.size() > 0);
            let stamp_changed =
                !cur_stamp.is_empty() && st_str(scope, st, b"lastStamp") != cur_stamp;

            if has_pend_items && let Some(pset) = pset_opt {
                let parr = pset.as_array(scope);
                pset.clear();
                let mut batch = Vec::with_capacity(parr.length() as usize);
                for j in 0..parr.length() {
                    if let Some(el) = parr.get_index(scope, j)
                        && tset.has(scope, el).unwrap_or(false)
                    {
                        batch.push(el);
                    }
                }
                if !batch.is_empty() {
                    let all_targets = tset.size() == batch.len();
                    let last_stamp_matches =
                        !burst_sched && !stamp_changed && !cur_stamp.is_empty();
                    let merge_pass2 = !all_targets
                        && (cur_refire || has_iframe || burst_sched || stamp_changed)
                        && !last_stamp_matches;
                    if merge_pass2 {
                        let tarr = tset.as_array(scope);
                        let mut all_t = Vec::with_capacity(tarr.length() as usize);
                        for j in 0..tarr.length() {
                            if let Some(t) = tarr.get_index(scope, j) {
                                all_t.push(t);
                            }
                        }
                        any_changed_check = true;
                        planned.push(PlannedEval {
                            obs,
                            st,
                            mode: FireMode::All,
                            targets: all_t,
                            evaluated_all: true,
                            root_ctx: None,
                        });
                    } else {
                        planned.push(PlannedEval {
                            obs,
                            st,
                            mode: FireMode::Initial,
                            targets: batch,
                            evaluated_all: all_targets || last_stamp_matches,
                            root_ctx: None,
                        });
                    }
                    continue;
                }
            }

            if (cur_refire || has_iframe || burst_sched || stamp_changed) && tset.size() > 0 {
                if !burst_sched && !stamp_changed && !cur_stamp.is_empty() {
                    continue;
                }
                let tarr = tset.as_array(scope);
                let mut targets = Vec::with_capacity(tarr.length() as usize);
                for j in 0..tarr.length() {
                    if let Some(t) = tarr.get_index(scope, j) {
                        targets.push(t);
                    }
                }
                if !targets.is_empty() {
                    any_changed_check = true;
                    planned.push(PlannedEval {
                        obs,
                        st,
                        mode: FireMode::ChangedOnly,
                        targets,
                        evaluated_all: true,
                        root_ctx: None,
                    });
                }
            }
        }

        if planned.is_empty() {
            ctx_arr.set_index(scope, 6, v8::Boolean::new(scope, any_deferred).into());
            if !any_deferred && !cur_stamp.is_empty() {
                let sv = v8::String::new(scope, &cur_stamp).unwrap();
                ctx_arr.set_index(scope, 3, sv.into());
            } else {
                ctx_arr.set_index(scope, 3, v8::String::empty(scope).into());
            }
            return;
        }

        let start_ms = if any_changed_check {
            observer_cache::perf_now_ms(scope, global)
        } else {
            0.0
        };
        let mut pass_cache = IoPassCache::default();

        // Phase 1b: build root clip headers and coalesce `compute_intersection_batch`
        // across observers sharing identical root space / bounds / margins so an
        // iframe layout pass runs AT MOST ONCE per frame.
        let mut group_idx_by_key: HashMap<
            IoBatchGroupKey,
            usize,
            BuildHasherDefault<observer_cache::FxHasher>,
        > = HashMap::default();
        let mut groups: Vec<(IoBatchPlan, Vec<usize>, Vec<i32>)> = Vec::new();
        for (pidx, item) in planned.iter_mut().enumerate() {
            let header = build_root_clip_context_header(scope, global, item.st, &mut pass_cache);
            if let Some(plan) =
                plan_intersection_batch(scope, global, &header, &item.targets, &mut pass_cache)
            {
                if let Some(&gidx) = group_idx_by_key.get(&plan.key) {
                    groups[gidx].1.push(pidx);
                    groups[gidx].2.extend_from_slice(&plan.target_nids);
                } else {
                    let gidx = groups.len();
                    let nids = plan.target_nids.clone();
                    group_idx_by_key.insert(plan.key.clone(), gidx);
                    groups.push((plan, vec![pidx], nids));
                }
            }
            item.root_ctx = Some(header);
        }
        for (plan, members, mut union_nids) in groups {
            if members.len() > 1 {
                union_nids.sort_unstable();
                union_nids.dedup();
            }
            if let Some(shared_map) = run_intersection_batch_plan(scope, &plan, &union_nids) {
                for pidx in members {
                    if let Some(rctx) = planned[pidx].root_ctx.as_mut() {
                        rctx.batch_results = Some(std::rc::Rc::clone(&shared_map));
                    }
                }
            }
        }

        // Phase 1c: evaluate all targets against the single frame snapshot and
        // queue delivery arrays (ZERO user JS callbacks invoked in Phase 1).
        let rect_ctor = global.get(scope, dk.into()).and_then(as_fn);
        let mut deliveries: Vec<(Local<v8::Object>, Local<v8::Object>, Local<v8::Array>)> =
            Vec::new();
        for item in &planned {
            if scope.is_execution_terminating() {
                return;
            }
            let Some(ref root_ctx) = item.root_ctx else {
                continue;
            };
            let ev = evaluate_observer_with_ctx(
                scope,
                global,
                ctx_arr,
                item.obs,
                item.st,
                &item.targets,
                item.mode,
                root_ctx,
                rect_ctor,
                &mut pass_cache,
            );
            if ev.saw_iframe {
                any_iframe_obs = true;
                let _ = item
                    .st
                    .set(scope, hit_k.into(), v8::Boolean::new(scope, true).into());
            }
            if ev.deferred_by_delay {
                any_deferred = true;
            }
            if item.evaluated_all && !ev.deferred_by_delay && !cur_stamp.is_empty() {
                set_st_str(scope, item.st, b"lastStamp", &cur_stamp);
            }
            if let Some(recs) = ev.records {
                deliveries.push((item.obs, item.st, recs));
            }
        }
        if any_changed_check && start_ms > 0.0 {
            ctx_arr.set_index(scope, 4, v8::Number::new(scope, start_ms).into());
        }
        ctx_arr.set_index(scope, 6, v8::Boolean::new(scope, any_deferred).into());

        // Phase 2: invoke all queued callbacks in registration order.
        let mut any_cb_fired = false;
        for (obs, st, recs) in deliveries {
            if scope.is_execution_terminating() {
                return;
            }
            if !st
                .get(scope, ck.into())
                .is_some_and(|v| v.boolean_value(scope))
            {
                continue;
            }
            if invoke_io_callback(scope, global, obs, st, recs) {
                any_cb_fired = true;
            }
        }
        if scope.is_execution_terminating() {
            return;
        }

        // Phase 3: update clean-frame stamp. For main-document observers whose
        // callback synchronously mutated layout (e.g. infinite scroll pushing a
        // sentinel below the fold ahead of a subsequent timer+scroll), run ONE
        // follow-up observation pass; iframe observers strictly coalesce to 1
        // batch per frame and pick up post-callback mutations on the next frame.
        let has_new_pending = idx_bool(scope, ctx_arr, 5);
        let stamp_end = if any_cb_fired {
            observer_cache::current_io_stamp(scope, global)
        } else {
            cur_stamp.clone()
        };
        if pass == 0
            && !any_iframe_obs
            && any_cb_fired
            && !stamp_end.is_empty()
            && stamp_end != cur_stamp
            && live_arr.length() > 0
        {
            cur_refire = true;
            cur_stamp = stamp_end;
            continue;
        }
        let clean_ok =
            !any_deferred && !has_new_pending && !cur_stamp.is_empty() && stamp_end == cur_stamp;
        if clean_ok {
            let sv = v8::String::new(scope, &cur_stamp).unwrap();
            ctx_arr.set_index(scope, 3, sv.into());
        } else {
            ctx_arr.set_index(scope, 3, v8::String::empty(scope).into());
            if any_cb_fired && stamp_end != cur_stamp && live_arr.length() > 0 {
                ctx_arr.set_index(scope, 2, v8::Boolean::new(scope, true).into());
                crate::webidl::core::runtime_shims::ensure_raf_scheduled(scope, global);
            }
        }
        break;
    }
}

webidl_cb!(fn cb_io_fire_burst(scope, args) -> Option<()> {
    let arr = as_arr(args.data())?;
    let (Some(ctx_arr), Some(obs), Some(st)) = (
        idx_arr(scope, arr, 0),
        idx_obj(scope, arr, 1),
        idx_obj(scope, arr, 2),
    ) else {
        return None;
    };
    let bk = istr(scope, b"burstScheduled");
    let _ = st.set(scope, bk.into(), v8::Boolean::new(scope, false).into());
    let ck = istr(scope, b"connected");
    let tk = istr(scope, b"targets");
    if !st
        .get(scope, ck.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        return None;
    }
    let tset = st.get(scope, tk.into()).and_then(as_set)?;
    let tarr = tset.as_array(scope);
    if tarr.length() == 0 {
        return None;
    }
    let mut targets = Vec::with_capacity(tarr.length() as usize);
    for i in 0..tarr.length() {
        if let Some(el) = tarr.get_index(scope, i) {
            targets.push(el);
        }
    }
    let global = scope.get_current_context().global(scope);
    let mut pass_cache = IoPassCache::default();
    fire_observer(
        scope,
        global,
        ctx_arr,
        obs,
        st,
        &targets,
        FireMode::ChangedOnly,
        &mut pass_cache,
    );
});

webidl_cb!(fn cb_io_mo_cb(scope, args) -> Option<()> {
    let ctx_arr = as_arr(args.data())?;
    schedule_io_refire(scope, ctx_arr);
});

fn schedule_io_refire(scope: &mut v8::PinScope<'_, '_>, ctx_arr: Local<v8::Array>) {
    if scope.is_execution_terminating() {
        return;
    }
    if idx_arr(scope, ctx_arr, 0).is_none_or(|a| a.length() == 0) {
        return;
    }
    if idx_bool(scope, ctx_arr, 2) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let last_clean = idx_str(scope, ctx_arr, 3).unwrap_or_default();
    if !last_clean.is_empty() {
        let cur = observer_cache::current_io_stamp(scope, global);
        if !cur.is_empty() && cur == last_clean {
            return;
        }
    }
    ctx_arr.set_index(scope, 2, v8::Boolean::new(scope, true).into());
    crate::webidl::core::runtime_shims::ensure_raf_scheduled(scope, global);
}

pub(crate) fn schedule_intersection_recheck(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let k = istr(scope, b"diting#g:io_ctx");
    let sym = v8::Private::for_api(scope, Some(k));
    if let Some(ctx_arr) = global.get_private(scope, sym).and_then(as_arr) {
        schedule_io_refire(scope, ctx_arr);
    }
}

webidl_cb!(fn cb_io_observe(scope, args) {
    let global = scope.get_current_context().global(scope);
    let Some(ctx_arr) = priv_get_arr(scope, global, b"diting#g:io_ctx") else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let Some(st) = get_io_st(scope, this) else {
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
    ensure_mo_wired(scope, global, ctx_arr, as_obj(el));

    let ck = istr(scope, b"connected");
    let tk = istr(scope, b"targets");
    // W3C Intersection Observer §2.2: `observe()` after `disconnect()` MUST
    // reactivate the observer and re-register it in `live_arr`.
    if !st
        .get(scope, ck.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        let _ = st.set(scope, ck.into(), v8::Boolean::new(scope, true).into());
    }
    if let Some(live_arr) = idx_arr(scope, ctx_arr, 0) {
        let this = args.this();
        let idx_v = call_method(scope, live_arr.into(), "indexOf", &[this.into()])
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(-1);
        if idx_v < 0 {
            let len = live_arr.length();
            live_arr.set_index(scope, len, this.into());
        }
    }
    let Some(tset) = st.get(scope, tk.into()).and_then(as_set) else {
        return;
    };
    if tset.has(scope, el).unwrap_or(false) {
        return;
    }
    let _ = tset.add(scope, el);
    // Keep `st.lastStamp` intact: `el` is queued in `pending` for Pass 1, and
    // existing targets only need Pass 2 re-evaluation if geometry/DOM actually moved.
    ctx_arr.set_index(scope, 3, v8::String::empty(scope).into());
    if let Some(el_obj) = as_obj(el)
        && observer_cache::is_node_in_other_doc(scope, global, el_obj) {
            let hit_k = istr(scope, b"hasIframeTarget");
            let _ = st.set(scope, hit_k.into(), v8::Boolean::new(scope, true).into());
        }
    let pk = istr(scope, b"pending");
    if let Some(pset) = st.get(scope, pk.into()).and_then(as_set) {
        let _ = pset.add(scope, el);
        ctx_arr.set_index(scope, 5, v8::Boolean::new(scope, true).into());
    }

    let qk = istr(scope, b"queued");
    let already_queued = st
        .get(scope, qk.into())
        .is_some_and(|v| v.boolean_value(scope));
    if !already_queued {
        let _ = st.set(scope, qk.into(), v8::Boolean::new(scope, true).into());
        crate::webidl::core::runtime_shims::ensure_raf_scheduled(scope, global);
    }
});

webidl_cb!(fn cb_io_take_records(scope, args, mut rv) {
    if get_io_st(scope, args.this()).is_none() {
        illegal_invocation(scope);
        return;
    }
    rv.set(v8::Array::new(scope, 0).into());
});

webidl_cb!(fn cb_io_unobserve(scope, args) {
    let Some(st) = get_io_st(scope, args.this()) else {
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
    let tk = istr(scope, b"targets");
    if let Some(tset) = st.get(scope, tk.into()).and_then(as_set) {
        let _ = tset.delete(scope, el);
    }
    let pk = istr(scope, b"pending");
    if let Some(pset) = st.get(scope, pk.into()).and_then(as_set) {
        let _ = pset.delete(scope, el);
    }
    let sk = istr(scope, b"sent");
    if let Some(sent_map) = st.get(scope, sk.into()).and_then(as_map) {
        let _ = sent_map.delete(scope, el);
    }
    let ltk = istr(scope, b"lastTimes");
    if let Some(lt_map) = st.get(scope, ltk.into()).and_then(as_map) {
        let _ = lt_map.delete(scope, el);
    }
    let empty_now = st
        .get(scope, tk.into())
        .and_then(as_set)
        .is_some_and(|tset| tset.size() == 0);
    if empty_now {
        let hit_k = istr(scope, b"hasIframeTarget");
        let _ = st.set(scope, hit_k.into(), v8::Boolean::new(scope, false).into());
        let qk = istr(scope, b"queued");
        let _ = st.set(scope, qk.into(), v8::Boolean::new(scope, false).into());
        if let Some(ctx_arr) = priv_get_arr(scope, global, b"diting#g:io_ctx")
            && let Some(live_arr) = idx_arr(scope, ctx_arr, 0) {
                let this = args.this();
                let idx_v = call_method(scope, live_arr.into(), "indexOf", &[this.into()])
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(-1);
                if idx_v >= 0 {
                    let iv: Local<v8::Value> = v8::Integer::new(scope, idx_v).into();
                    let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
                    let _ = call_method(scope, live_arr.into(), "splice", &[iv, one]);
                }
            }
    }
});

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub fn install_intersection_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };

    // IntersectionObserverEntry
    let Some((e_ctor, ep)) = build_iface(
        scope,
        global,
        "IntersectionObserverEntry",
        1,
        cb_ioe_illegal_ctor,
        None,
    ) else {
        return;
    };
    for (i, &m) in IOE_PROPS.iter().enumerate() {
        let idx_v: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
        if let Some(gf) = make_native_fn(scope, cb_ioe_get, &format!("get {m}"), 0, Some(idx_v)) {
            let fk: Local<Name> = v8::String::new(scope, m).unwrap().into();
            define_accessor(scope, &h, ep, fk, Some(gf), None, true, true);
        }
    }
    seal_iface(scope, e_ctor, ep);

    // Shared context array:
    // [live_arr, ep, refire_due, last_clean_stamp, last_refire_ms, has_pending, has_deferred]
    let ctx_arr = v8::Array::new(scope, 7);
    ctx_arr.set_index(scope, 0, v8::Array::new(scope, 0).into());
    ctx_arr.set_index(scope, 1, ep.into());
    ctx_arr.set_index(scope, 2, v8::Boolean::new(scope, false).into());
    ctx_arr.set_index(scope, 3, v8::String::empty(scope).into());
    ctx_arr.set_index(scope, 4, v8::Number::new(scope, 0.0).into());
    ctx_arr.set_index(scope, 5, v8::Boolean::new(scope, false).into());
    ctx_arr.set_index(scope, 6, v8::Boolean::new(scope, false).into());
    let io_priv_k = istr(scope, b"diting#g:io_ctx");
    let io_priv_sym = v8::Private::for_api(scope, Some(io_priv_k));
    let _ = global.set_private(scope, io_priv_sym, ctx_arr.into());

    // IntersectionObserver
    if let Some((ctor, ip)) =
        build_iface(scope, global, "IntersectionObserver", 1, cb_io_ctor, None)
    {
        for (i, &prop) in IO_PROPS.iter().enumerate() {
            let idx_v: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
            if let Some(gf) = make_native_fn(
                scope,
                cb_io_prop_get,
                &format!("get {prop}"),
                0,
                Some(idx_v),
            ) {
                let fk: Local<Name> = v8::String::new(scope, prop).unwrap().into();
                define_accessor(scope, &h, ip, fk, Some(gf), None, true, true);
            }
        }
        define_method_on(scope, ip, "disconnect", 0, cb_io_disconnect, None);
        define_method_on(scope, ip, "observe", 1, cb_io_observe, None);
        define_method_on(scope, ip, "takeRecords", 0, cb_io_take_records, None);
        define_method_on(scope, ip, "unobserve", 1, cb_io_unobserve, None);
        seal_iface(scope, ctor, ip);
    }
    crate::webidl::cssom::geometry_utils::install_geometry_utils(scope, global);
}

#[cfg(test)]
mod wave17c_io_tests {
    use super::*;
    use crate::layout_host::{
        DomFallbackBoxGeom, DomFontCssRule, DomInnerTextStyle, DomIoStyleProps, DomSyncedFontFace,
        IoBatchRequest, IoBatchTargetResult, LayoutStyleHost, RegisteredPropReply, WritePlacement,
    };
    use std::cell::Cell;
    use std::rc::Rc;

    struct CountingIoHost {
        batch_calls: Cell<usize>,
        total_targets_eval: Cell<usize>,
        stamp_rev: Cell<u64>,
        intersecting: Cell<bool>,
    }

    impl CountingIoHost {
        fn new() -> Rc<Self> {
            Rc::new(Self {
                batch_calls: Cell::new(0),
                total_targets_eval: Cell::new(0),
                stamp_rev: Cell::new(1),
                intersecting: Cell::new(true),
            })
        }
    }

    impl LayoutStyleHost for CountingIoHost {
        fn scroll_pos(&self, _: i32, _: bool) -> (f64, f64) {
            (0.0, 0.0)
        }
        fn set_scroll_axis(&self, _: i32, _: bool, _: bool, _: f64) -> bool {
            false
        }
        fn has_layout_observers(&self) -> bool {
            true
        }
        fn invalidate_layout(&self, _: bool) {}
        fn invalidate_attr_layout(&self, _: i32, _: &str, _: Option<&str>, _: Option<&str>) {}
        fn csp_meta(&self, _: Option<&str>) -> bool {
            false
        }
        fn set_viewport(&self, _: f32, _: f32) {}
        fn set_media_env(&self, _: Vec<(String, String)>, _: bool) {}
        fn document_base_url(&self) -> String {
            "https://speedometer.test/".to_string()
        }
        fn document_write(&self, _: Option<&str>) -> Vec<WritePlacement> {
            Vec::new()
        }
        fn computed_style_prop(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
            None
        }
        fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
            None
        }
        fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn registered_prop_query(&self, _: Option<&str>) -> RegisteredPropReply {
            RegisteredPropReply::Entries(Vec::new())
        }
        fn css_zoom(&self, _: i32) -> f64 {
            1.0
        }
        fn has_display_none_chain_in(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<bool> {
            Some(false)
        }
        fn anim_candidate_selectors(&self) -> Option<(String, String)> {
            None
        }
        fn add_css_transition(&self, _: i32, _: &str, _: &str, _: &str, _: f64, _: f64, _: &str) {}
        fn layout_rect(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
            Some([0.0, 0.0, 100.0, 40.0])
        }
        fn local_geom(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
            Some([0.0, 0.0, 100.0, 40.0, 0.0, 0.0, 0.0, 0.0, 100.0, 40.0])
        }
        fn iframe_host_geom(&self, _: i32, _: &str) -> Option<[f64; 15]> {
            None
        }
        fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
            None
        }
        fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
            Some((1280.0, 720.0))
        }
        fn fallback_box_geom(&self, _: i32, _: bool) -> DomFallbackBoxGeom {
            DomFallbackBoxGeom::default()
        }
        fn is_viewport_fixed(&self, _: i32) -> bool {
            false
        }
        fn is_scroll_container(&self, _: i32, _: &str) -> bool {
            false
        }
        fn scrollbar_hit(&self, _: i32, _: f32, _: f32, _: &str) -> Option<(u8, f64)> {
            None
        }
        fn text_elem_rects(&self, _: bool, _: i32, _: u32, _: u32) -> Option<Vec<[f64; 4]>> {
            None
        }
        fn paint_order(&self) -> Vec<i32> {
            Vec::new()
        }
        fn event_offset(&self, _: i32, _: f32, _: f32) -> Option<[f64; 2]> {
            None
        }
        fn observer_geom_stamp(&self) -> String {
            format!("io-{}", self.stamp_rev.get())
        }
        fn inner_text(&self, _: i32) -> Option<String> {
            None
        }
        fn inner_text_style(&self, _: i32) -> Option<DomInnerTextStyle> {
            None
        }
        fn font_validate(&self, _: u64, _: &str) -> bool {
            false
        }
        fn font_sync(&self, _: u32, _: Vec<DomSyncedFontFace>) {}
        fn font_css_rules(&self, _: u32, _: &str) -> Vec<DomFontCssRule> {
            Vec::new()
        }
        fn compute_intersection_batch(&self, req: &IoBatchRequest<'_>) -> Vec<IoBatchTargetResult> {
            self.batch_calls.set(self.batch_calls.get() + 1);
            self.total_targets_eval
                .set(self.total_targets_eval.get() + req.target_nids.len());
            let is_in = self.intersecting.get();
            req.target_nids
                .iter()
                .map(|&nid| IoBatchTargetResult {
                    nid,
                    active: true,
                    rx: 0.0,
                    ry: if is_in { 10.0 } else { 2000.0 },
                    rw: 100.0,
                    rh: 40.0,
                    ix0: 0.0,
                    iy0: if is_in { 10.0 } else { 0.0 },
                    iw: if is_in { 100.0 } else { 0.0 },
                    ih: if is_in { 40.0 } else { 0.0 },
                    overlaps: is_in,
                    ratio: if is_in { 1.0 } else { 0.0 },
                    zero_root_bounds: false,
                    null_root_bounds: false,
                    used_iframe: matches!(
                        req.space,
                        crate::layout_host::IoBatchTargetSpace::SingleIframeToMain { .. }
                            | crate::layout_host::IoBatchTargetSpace::SameDoc {
                                iframe_root_and_vp: Some(_)
                            }
                    ),
                })
                .collect()
        }
    }

    #[test]
    fn wave17c_io_two_phase_coalesced_batch_and_clean_frame_skip() {
        let host = CountingIoHost::new();
        let (mut vm, _dom, _core) =
            crate::webidl::iframe::iframe_cleanup_extra::tests::boot_iframe_vm_with_host(
                Rc::clone(&host) as Rc<dyn LayoutStyleHost>,
            );

        // Nuxt-style multi-observer setup inside an iframe: 12 observers sharing the
        // same implicit root watching 60 links, where Observer 0's callback mutates
        // DOM AND disconnects Observer 11 mid-delivery!
        let setup = r#"
        (() => {
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            const fd = f.contentDocument;
            const log = [];
            const obsList = [];
            const els = [];
            for (let o = 0; o < 12; o++) {
                const idx = o;
                const io = new IntersectionObserver((entries) => {
                    log.push(idx + ':' + entries.length + ':' + entries[0].isIntersecting);
                    if (idx === 0 && log.length === 1) {
                        // Mutate iframe DOM inside Phase 2 callback (must NOT force Pass 2 re-layout
                        // inside the SAME frame, and must be observed cleanly on Frame 2!).
                        els[0].setAttribute('data-prefetched', '1');
                        obsList[11].disconnect();
                    }
                });
                obsList.push(io);
                for (let k = 0; k < 5; k++) {
                    const a = fd.createElement('a');
                    fd.body.appendChild(a);
                    els.push(a);
                    io.observe(a);
                }
            }
            globalThis.__ioFrame = f;
            globalThis.__ioLog = log;
            globalThis.__ioObs = obsList;
            globalThis.__ioEls = els;
            return 'ready';
        })()
        "#;
        assert_eq!(vm.eval_string(setup).unwrap(), "ready");

        // Frame 1: ALL 12 observers MUST coalesce into ONE single batch layout call!
        vm.with_scope(|s| {
            let g = s.get_current_context().global(s);
            deliver_intersection_observations_on_frame(s, g);
        });
        assert_eq!(
            host.batch_calls.get(),
            1,
            "12 same-root observers must coalesce into 1 compute_intersection_batch call (zero Pass-2 double layout)"
        );
        // Observer 0..10 fired (11 total); Observer 11 was disconnected by Observer 0 in Phase 2.
        assert_eq!(
            vm.eval_string("String(globalThis.__ioLog.length)").unwrap(),
            "11",
            "observers 0..10 must fire in order and disconnected observer 11 must be skipped"
        );
        assert_eq!(vm.eval_string("globalThis.__ioLog[0]").unwrap(), "0:5:true");

        // Frame 2: picks up post-callback DOM mutation (and flips intersecting -> false to prove re-eval!).
        host.intersecting.set(false);
        host.stamp_rev.set(2);
        vm.with_scope(|s| {
            let g = s.get_current_context().global(s);
            deliver_intersection_observations_on_frame(s, g);
        });
        assert_eq!(
            host.batch_calls.get(),
            2,
            "Frame 2 must coalesce all 11 live observers into 1 batch call"
        );
        assert_eq!(
            vm.eval_string("String(globalThis.__ioLog.length)").unwrap(),
            "22",
            "all 11 live observers must receive the intersection change on Frame 2"
        );
        assert_eq!(
            vm.eval_string("globalThis.__ioLog[11]").unwrap(),
            "0:5:false"
        );

        // Frames 3..102 (100 clean frames with no DOM/style/scroll change):
        // O(1) clean-frame fast exit must issue ZERO batch calls!
        let before_clean = host.batch_calls.get();
        for _ in 0..100 {
            vm.with_scope(|s| {
                let g = s.get_current_context().global(s);
                deliver_intersection_observations_on_frame(s, g);
            });
        }
        assert_eq!(
            host.batch_calls.get(),
            before_clean,
            "100 clean frames must execute 0 compute_intersection_batch calls"
        );

        // Observing a brand-new element on a clean frame must STILL deliver immediately.
        vm.eval_string(
            "(() => { const a = globalThis.__ioFrame.contentDocument.createElement('a'); globalThis.__ioFrame.contentDocument.body.appendChild(a); globalThis.__ioObs[0].observe(a); })()",
        )
        .unwrap();
        vm.with_scope(|s| {
            let g = s.get_current_context().global(s);
            deliver_intersection_observations_on_frame(s, g);
        });
        assert_eq!(
            vm.eval_string("String(globalThis.__ioLog.length)").unwrap(),
            "23",
            "newly observed target must deliver its initial entry immediately"
        );
    }

    #[test]
    #[ignore]
    fn bench_wave17c_io_nuxt_frame_delivery() {
        let host = CountingIoHost::new();
        let (mut vm, _dom, _core) =
            crate::webidl::iframe::iframe_cleanup_extra::tests::boot_iframe_vm_with_host(
                Rc::clone(&host) as Rc<dyn LayoutStyleHost>,
            );
        vm.eval_string(
            r#"(() => {
                const f = document.createElement('iframe');
                document.body.appendChild(f);
                const fd = f.contentDocument;
                globalThis.__cnt = 0;
                for (let o = 0; o < 20; o++) {
                    const io = new IntersectionObserver((es) => { globalThis.__cnt += es.length; });
                    for (let k = 0; k < 5; k++) {
                        const a = fd.createElement('a');
                        fd.body.appendChild(a);
                        io.observe(a);
                    }
                }
            })()"#,
        )
        .unwrap();
        // Warm initial frame
        vm.with_scope(|s| {
            let g = s.get_current_context().global(s);
            deliver_intersection_observations_on_frame(s, g);
        });
        let b0 = host.batch_calls.get();
        let t_clean = std::time::Instant::now();
        for _ in 0..5_000 {
            vm.with_scope(|s| {
                let g = s.get_current_context().global(s);
                deliver_intersection_observations_on_frame(s, g);
            });
        }
        let clean_ns = t_clean.elapsed().as_nanos() as f64 / 5_000.0;
        let clean_batches = host.batch_calls.get() - b0;

        let b1 = host.batch_calls.get();
        let t_dirty = std::time::Instant::now();
        for i in 0..200 {
            host.stamp_rev.set(10 + i);
            vm.with_scope(|s| {
                let g = s.get_current_context().global(s);
                deliver_intersection_observations_on_frame(s, g);
            });
        }
        let dirty_us = t_dirty.elapsed().as_secs_f64() * 1e6 / 200.0;
        let dirty_batches = host.batch_calls.get() - b1;
        eprintln!(
            "BENCH IO (20 observers x 5 iframe targets): clean={clean_ns:.1} ns/frame (batches={clean_batches}/5000), dirty={dirty_us:.1} us/frame (batches={dirty_batches}/200)"
        );
    }
}
