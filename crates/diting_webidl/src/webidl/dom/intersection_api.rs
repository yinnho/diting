//! Native WebIDL `IntersectionObserver` & `IntersectionObserverEntry` (Phase C3b).
//! Replaces `platform/intersection.impl.js`.

use super::intersection_geom::{
    build_root_clip_context, evaluate_target_intersection, make_rect_init, parse_io_init, ro_rect,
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

#[derive(Default)]
struct FireOutcome {
    fired_callback: bool,
    deferred_by_delay: bool,
    saw_iframe: bool,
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
) -> FireOutcome {
    let mut outcome = FireOutcome::default();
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

    let root_ctx = build_root_clip_context(scope, global, st, targets, pass_cache);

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
    let mut min_wait_ms: Option<f64> = None;
    let mut cached_now: Option<(Local<v8::Value>, f64)> = None;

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
        let tg = evaluate_target_intersection(scope, global, &root_ctx, to, pass_cache);
        if tg.used_iframe {
            outcome.saw_iframe = true;
        }
        if !tg.active && prev_key.is_none() {
            // W3C IO §3.2.8 & issue #456/#457: skip initial notification when the
            // target is disconnected in the same document or in an inactive/frameless
            // document (defaultView === null, e.g. createHTMLDocument). A detached
            // target in a separate active browsing context (e.g. window.open() popup)
            // still emits an initial non-intersecting entry per Chrome / WPT.
            let conn_k = istr(scope, b"isConnected");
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
            let top_doc = prop_obj(scope, global, "document");
            let in_other_active_doc = target_has_active_view
                && target_doc
                    .zip(top_doc)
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
        } else {
            let root_b = if tg.active && !tg.zero_root_bounds {
                make_rect_init(
                    scope,
                    root_ctx.rb_x0,
                    root_ctx.rb_y0,
                    (root_ctx.rb_x1 - root_ctx.rb_x0).max(0.0),
                    (root_ctx.rb_y1 - root_ctx.rb_y0).max(0.0),
                )
            } else {
                make_rect_init(scope, 0.0, 0.0, 0.0, 0.0)
            };
            ro_rect(scope, global, root_b.into())
        };
        let bcr_init = if tg.active {
            make_rect_init(scope, tg.rx, tg.ry, tg.rw, tg.rh)
        } else {
            make_rect_init(scope, 0.0, 0.0, 0.0, 0.0)
        };
        let bcr_ro = ro_rect(scope, global, bcr_init.into());
        let ir_init = if tg.active && tg.overlaps {
            make_rect_init(scope, tg.ix0, tg.iy0, tg.iw, tg.ih)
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
        vals.set_index(scope, 5, v8::Boolean::new(scope, target_visible).into());
        vals.set_index(scope, 6, v8::Number::new(scope, tg.ratio).into());
        vals.set_index(scope, 7, target);
        let pk_ioe = io_priv(scope, b"diting:ioe_vals");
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

    if rec_count == 0 {
        return outcome;
    }
    if !is_initial {
        let _ = st.set(
            scope,
            fk.into(),
            v8::Integer::new_from_unsigned(scope, fires + 1).into(),
        );
    }
    let cbk = istr(scope, b"callback");
    if let Some(cb) = st.get(scope, cbk.into()).and_then(as_fn) {
        outcome.fired_callback = true;
        let cb_win =
            crate::webidl::iframe::iframe_context::object_iframe_win(scope, global, cb.into());
        let is_xo = cb_win
            .is_some_and(|w| crate::webidl::iframe::iframe_context::is_win_xo_or_sb(scope, w));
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
    }
    outcome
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
    if live_arr.length() == 0 {
        return;
    }
    let mut snapshot = Vec::with_capacity(live_arr.length() as usize);
    for i in 0..live_arr.length() {
        if let Some(obs) = idx_obj(scope, live_arr, i) {
            snapshot.push(obs);
        }
    }
    let ck = istr(scope, b"connected");
    let tk = istr(scope, b"targets");
    let pk = istr(scope, b"pending");
    let qk = istr(scope, b"queued");
    let hit_k = istr(scope, b"hasIframeTarget");
    let bk = istr(scope, b"burstScheduled");
    let mut pass_cache = IoPassCache::default();

    // Pass 1: flush initial observations for newly observed targets. When an
    // observer also has pre-existing targets and a Pass 2 re-evaluation is due
    // in the same frame, merge into a single `FireMode::All` sweep so we only
    // run `compute_intersection_batch` (and iframe layout) once per frame.
    let mut initially_flushed: Vec<bool> = vec![false; snapshot.len()];
    let mut pass1_stamp_changed = false;
    let mut pass1_deferred = false;
    let mut cached_stamp: Option<String> = None;
    for (idx, &obs) in snapshot.iter().enumerate() {
        if scope.is_execution_terminating() {
            return;
        }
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
        let (Some(pset), Some(tset)) = (
            st.get(scope, pk.into()).and_then(as_set),
            st.get(scope, tk.into()).and_then(as_set),
        ) else {
            continue;
        };
        let parr = pset.as_array(scope);
        if parr.length() == 0 {
            continue;
        }
        pset.clear();
        let mut batch = Vec::with_capacity(parr.length() as usize);
        for i in 0..parr.length() {
            if let Some(el) = parr.get_index(scope, i)
                && tset.has(scope, el).unwrap_or(false)
            {
                batch.push(el);
            }
        }
        if batch.is_empty() {
            continue;
        }
        let stamp_before = cached_stamp
            .get_or_insert_with(|| observer_cache::current_io_stamp(scope, global))
            .clone();
        let all_targets = tset.size() == batch.len();
        let has_iframe = st
            .get(scope, hit_k.into())
            .is_some_and(|v| v.boolean_value(scope));
        let burst_sched = st
            .get(scope, bk.into())
            .is_some_and(|v| v.boolean_value(scope));
        let last_stamp_matches = !burst_sched
            && !stamp_before.is_empty()
            && st_str(scope, st, b"lastStamp") == stamp_before;
        let merge_pass2 =
            !all_targets && (refire_due || has_iframe || burst_sched) && !last_stamp_matches;

        let (outcome, evaluated_all) = if merge_pass2 {
            let tarr = tset.as_array(scope);
            let mut all_t = Vec::with_capacity(tarr.length() as usize);
            for i in 0..tarr.length() {
                if let Some(t) = tarr.get_index(scope, i) {
                    all_t.push(t);
                }
            }
            let out = fire_observer(
                scope,
                global,
                ctx_arr,
                obs,
                st,
                &all_t,
                FireMode::All,
                &mut pass_cache,
            );
            (out, true)
        } else {
            let out = fire_observer(
                scope,
                global,
                ctx_arr,
                obs,
                st,
                &batch,
                FireMode::Initial,
                &mut pass_cache,
            );
            (out, all_targets || last_stamp_matches)
        };
        if outcome.saw_iframe {
            let _ = st.set(scope, hit_k.into(), v8::Boolean::new(scope, true).into());
        }
        if outcome.deferred_by_delay {
            pass1_deferred = true;
        }
        let stamp_still_same = if outcome.fired_callback {
            pass_cache.clear();
            let post = observer_cache::current_io_stamp(scope, global);
            let same = !stamp_before.is_empty() && post == stamp_before;
            if !same {
                pass1_stamp_changed = true;
            }
            cached_stamp = Some(post);
            same
        } else {
            !stamp_before.is_empty()
        };
        if evaluated_all && !outcome.deferred_by_delay && stamp_still_same {
            initially_flushed[idx] = true;
            set_st_str(scope, st, b"lastStamp", &stamp_before);
        }
    }

    // If any Pass 1 callback mutated geometry/scroll, earlier Pass 1 observers
    // must re-check against the post-mutation geometry in Pass 2.
    if pass1_stamp_changed {
        initially_flushed.fill(false);
    }

    // Pass 2: if a mutation/scroll/animation recheck was requested (or any
    // observer watches cross-document iframe targets whose intermediate frame
    // may have mutated), check the unified main+iframe geometry stamp and
    // re-evaluate ChangedOnly observers only when the stamp moved.
    let any_iframe_obs = snapshot.iter().any(|&obs| {
        get_io_st(scope, obs).is_some_and(|st| {
            st.get(scope, hit_k.into())
                .is_some_and(|v| v.boolean_value(scope))
        })
    });
    if !refire_due && !any_iframe_obs {
        return;
    }
    let stamp_start =
        cached_stamp.unwrap_or_else(|| observer_cache::current_io_stamp(scope, global));
    let last_clean = idx_str(scope, ctx_arr, 3).unwrap_or_default();
    if !stamp_start.is_empty() && last_clean == stamp_start {
        return;
    }
    let mut cur_stamp = stamp_start.clone();
    let mut any_evaluated = false;
    let mut start_ms = 0.0f64;
    let mut any_deferred = pass1_deferred;
    let mut stamp_changed = false;
    for (idx, obs) in snapshot.into_iter().enumerate() {
        if scope.is_execution_terminating() {
            return;
        }
        if initially_flushed[idx] {
            continue;
        }
        let Some(st) = get_io_st(scope, obs) else {
            continue;
        };
        if !st
            .get(scope, ck.into())
            .is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let Some(tset) = st.get(scope, tk.into()).and_then(as_set) else {
            continue;
        };
        if tset.size() == 0 {
            continue;
        }
        let burst_sched = st
            .get(scope, bk.into())
            .is_some_and(|v| v.boolean_value(scope));
        if burst_sched {
            any_deferred = true;
        }
        if !burst_sched && !cur_stamp.is_empty() && st_str(scope, st, b"lastStamp") == cur_stamp {
            continue;
        }
        if !any_evaluated {
            start_ms = observer_cache::perf_now_ms(scope, global);
            any_evaluated = true;
        }
        let tarr = tset.as_array(scope);
        let mut targets = Vec::with_capacity(tarr.length() as usize);
        for i in 0..tarr.length() {
            if let Some(t) = tarr.get_index(scope, i) {
                targets.push(t);
            }
        }
        let outcome = fire_observer(
            scope,
            global,
            ctx_arr,
            obs,
            st,
            &targets,
            FireMode::ChangedOnly,
            &mut pass_cache,
        );
        if outcome.saw_iframe {
            let _ = st.set(scope, hit_k.into(), v8::Boolean::new(scope, true).into());
        }
        if outcome.deferred_by_delay {
            any_deferred = true;
        }
        if !outcome.deferred_by_delay && !cur_stamp.is_empty() {
            set_st_str(scope, st, b"lastStamp", &cur_stamp);
        }
        if outcome.fired_callback {
            pass_cache.clear();
            let next_stamp = observer_cache::current_io_stamp(scope, global);
            if next_stamp != stamp_start {
                stamp_changed = true;
            }
            cur_stamp = next_stamp;
        }
    }
    if any_evaluated && start_ms > 0.0 {
        ctx_arr.set_index(scope, 4, v8::Number::new(scope, start_ms).into());
    }
    let clean_ok = !any_deferred
        && !stamp_changed
        && !pass1_stamp_changed
        && !stamp_start.is_empty()
        && cur_stamp == stamp_start
        && (!any_evaluated || observer_cache::current_io_stamp(scope, global) == stamp_start);
    if clean_ok {
        let sv = v8::String::new(scope, &stamp_start).unwrap();
        ctx_arr.set_index(scope, 3, sv.into());
    } else {
        ctx_arr.set_index(scope, 3, v8::String::empty(scope).into());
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
    let _ = fire_observer(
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

    // Shared context array: [live_arr, ep, pending_bool, last_clean_stamp, last_refire_ms]
    let ctx_arr = v8::Array::new(scope, 5);
    ctx_arr.set_index(scope, 0, v8::Array::new(scope, 0).into());
    ctx_arr.set_index(scope, 1, ep.into());
    ctx_arr.set_index(scope, 2, v8::Boolean::new(scope, false).into());
    ctx_arr.set_index(scope, 3, v8::String::empty(scope).into());
    ctx_arr.set_index(scope, 4, v8::Number::new(scope, 0.0).into());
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
