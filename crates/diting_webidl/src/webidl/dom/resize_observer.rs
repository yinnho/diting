//! Native Rust `ResizeObserver`, `ResizeObserverEntry`, and `ResizeObserverSize`
//! implementing W3C Resize Observer §4.2 (HTML "Update the rendering" depth-limited
//! delivery loop, loop error event, idempotent `observe()`, per-document MO wiring,
//! and cross-realm callback exception reporting).

use crate::webidl::core::async_shims::call_hide_own;
use crate::webidl::core::convert::{fail, illegal_invocation, throw_type_error};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_map, as_obj, idx_arr, idx_obj, priv_get, priv_has, priv_key as ro_priv_key,
    priv_set, prop_bool, prop_fn, prop_obj, prop_set, webidl_cb,
};
use crate::webidl::core::value_families::{
    build_iface, is_instance_of_global, parse_optional_dict, seal_iface,
};
use crate::webidl::dom::intersection_api::observer_cache::{RoPassCache, is_node_in_other_doc};
use crate::webidl::fetch::blob_form::{call_method, get_prop, v8_str};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{
    RawCb, define_accessor as define_win_acc, make_native_fn,
};
use crate::webidl::window::tail_chrome157::make_ctor;
use v8::{Local, Name, PropertyAttribute};

pub(crate) const PRIV_ROE_VALS: &[u8] = b"diting#roe_vals";
pub(crate) const PRIV_ROS_VALS: &[u8] = b"diting#ros_vals";
const PRIV_RO_WIRED: &[u8] = b"diting#ro_wired";

const ROE_PROPS: &[&str] = &[
    "target",
    "contentRect",
    "contentBoxSize",
    "borderBoxSize",
    "devicePixelContentBoxSize",
];
const ROS_PROPS: &[&str] = &["inlineSize", "blockSize"];

fn ro_ctx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let k = v8_str(scope, "diting#g:ro_ctx");
    let sym = v8::Private::for_api(scope, Some(k));
    global.get_private(scope, sym).and_then(as_arr)
}

fn ro_get_last_stamp(scope: &mut v8::PinScope<'_, '_>, ro: Local<'_, v8::Object>) -> String {
    let pk = ro_priv_key(scope, "diting.ro.lastStamp");
    ro.get_private(scope, pk)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn ro_set_last_stamp(scope: &mut v8::PinScope<'_, '_>, ro: Local<'_, v8::Object>, stamp: &str) {
    let pk = ro_priv_key(scope, "diting.ro.lastStamp");
    let sv = v8_str(scope, stamp);
    let _ = ro.set_private(scope, pk, sv.into());
}

fn ro_has_iframe_target(scope: &mut v8::PinScope<'_, '_>, ro: Local<'_, v8::Object>) -> bool {
    let pk = ro_priv_key(scope, "diting.ro.hasIframeTarget");
    ro.get_private(scope, pk)
        .is_some_and(|v| v.boolean_value(scope))
}

fn ro_set_iframe_target(scope: &mut v8::PinScope<'_, '_>, ro: Local<'_, v8::Object>, val: bool) {
    let pk = ro_priv_key(scope, "diting.ro.hasIframeTarget");
    let bv = v8::Boolean::new(scope, val);
    let _ = ro.set_private(scope, pk, bv.into());
}

fn ro_clear_clean_stamp(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some(ctx) = ro_ctx(scope, global) {
        ctx.set_index(scope, 7, v8::String::empty(scope).into());
    }
}

/// W3C Resize Observer §4.2 "calculate depth for node" over the shadow-including
/// tree (`parentNode` / `ShadowRoot.host`). Connected elements return `>= 2`;
/// disconnected elements return `1` so fresh frames (`depth = 0`) still deliver
/// disconnect notifications without triggering false loop errors.
fn calculate_node_depth(scope: &mut v8::PinScope<'_, '_>, node: Local<'_, v8::Object>) -> usize {
    if !prop_bool(scope, node, "isConnected") {
        return 1;
    }
    let mut depth: usize = 1;
    let mut cur = Local::new(scope, node);
    for _ in 0..512 {
        let next = prop_obj(scope, cur, "parentNode").or_else(|| {
            let is_sr =
                get_prop(scope, cur, "nodeType").and_then(|v| v.int32_value(scope)) == Some(11);
            if is_sr {
                prop_obj(scope, cur, "host")
            } else {
                None
            }
        });
        let Some(p) = next else {
            break;
        };
        depth += 1;
        cur = p;
    }
    depth
}

fn report_ro_callback_exception(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
    exc: Local<'_, v8::Value>,
) {
    if let Some(child_win) =
        crate::webidl::iframe::iframe_context::object_iframe_win(scope, global, cb.into())
    {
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

fn deliver_ro_loop_error(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let m_v = v8_str(
        scope,
        "ResizeObserver loop completed with undelivered notifications.",
    );
    let s_v = v8_str(scope, "");
    let l_v = v8::Integer::new(scope, 0);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:reportUncaught",
        &[m_v.into(), s_v.into(), l_v.into(), null_v],
    );
}

webidl_cb!(pub(crate) fn cb_roe_illegal_ctor(scope, args) {
    let pre = if args.is_construct_call() {
        Some("Failed to construct 'ResizeObserverEntry'")
    } else {
        None
    };
    fail(scope, "Illegal constructor", pre);
});

webidl_cb!(pub(crate) fn cb_ros_illegal_ctor(scope, args) {
    let pre = if args.is_construct_call() {
        Some("Failed to construct 'ResizeObserverSize'")
    } else {
        None
    };
    fail(scope, "Illegal constructor", pre);
});

// data: 0..=4 ResizeObserverEntry prop index, 100..=101 ResizeObserverSize prop index
webidl_cb!(pub(crate) fn cb_roe_get(scope, args, mut rv) {
    let raw = args.data().int32_value(scope).unwrap_or(-1);
    let (pk, idx) = if raw >= 100 {
        (PRIV_ROS_VALS, (raw - 100) as u32)
    } else if raw >= 0 {
        (PRIV_ROE_VALS, raw as u32)
    } else {
        illegal_invocation(scope);
        return;
    };
    let Some(vals) = priv_get(scope, args.this(), pk).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    rv_opt(&mut rv, vals.get_index(scope, idx));
});

fn ensure_ro_live(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    obs: Local<v8::Object>,
) {
    let Some(ctx) = ro_ctx(scope, global) else {
        return;
    };
    let Some(live) = idx_arr(scope, ctx, 4) else {
        return;
    };
    let idx = call_method(scope, live.into(), "indexOf", &[obs.into()])
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if idx < 0 {
        let len = live.length();
        live.set_index(scope, len, obs.into());
    }
}

fn remove_ro_live(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    obs: Local<v8::Object>,
) {
    let Some(ctx) = ro_ctx(scope, global) else {
        return;
    };
    let Some(live) = idx_arr(scope, ctx, 4) else {
        return;
    };
    for i in 0..live.length() {
        if crate::webidl::core::v8_util::own_index(scope, live, i)
            .is_some_and(|v| v.strict_equals(obs.into()))
        {
            crate::webidl::core::v8_util::arr_splice_remove_one(scope, live, i);
            break;
        }
    }
}

fn wire_ro_mo_on_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    ctx: Local<v8::Array>,
    doc: Local<v8::Object>,
) {
    let Some(root_node) =
        prop_obj(scope, doc, "documentElement").or_else(|| prop_obj(scope, doc, "body"))
    else {
        return;
    };
    let root_raw =
        crate::webidl::core::dispatch::unwrap_platform_proxy(scope, root_node).unwrap_or(root_node);
    if priv_has(scope, root_raw, PRIV_RO_WIRED) {
        return;
    }
    let Some(mo_ctor) = prop_fn(scope, global, "MutationObserver") else {
        return;
    };
    let Some(mo_cb) = v8::Function::builder_raw(cb_ro_mo_cb)
        .data(ctx.into())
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
    let tr: Local<v8::Value> = v8::Boolean::new(tc, true).into();
    for k in ["attributes", "childList", "characterData", "subtree"] {
        let ks = v8_str(tc, k);
        let _ = opts.set(tc, ks.into(), tr);
    }
    let _ = call_method(tc, mo, "observe", &[root_node.into(), opts.into()]);
    priv_set(tc, root_raw, PRIV_RO_WIRED, mo.into());
}

fn ensure_ro_mo_wired(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    target_opt: Option<Local<v8::Object>>,
) {
    let Some(ctx) = ro_ctx(scope, global) else {
        return;
    };
    if let Some(top_doc) = prop_obj(scope, global, "document") {
        wire_ro_mo_on_doc(scope, global, ctx, top_doc);
    }
    if let Some(target) = target_opt
        && let Some(tdoc) = prop_obj(scope, target, "ownerDocument")
    {
        wire_ro_mo_on_doc(scope, global, ctx, tdoc);
    }
}

webidl_cb!(pub(crate) fn cb_ro_mo_cb(scope, args) {
    let Some(ctx) = as_arr(args.data()) else {
        return;
    };
    let Some(live) = idx_arr(scope, ctx, 4) else {
        return;
    };
    if live.length() == 0 {
        return;
    }
    let global = scope.get_current_context().global(scope);
    crate::webidl::core::runtime_shims::ensure_raf_scheduled(scope, global);
});

/// Fast check for whether this realm currently has any live `ResizeObserver`.
pub(crate) fn has_active_observers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    ro_ctx(scope, global)
        .and_then(|ctx| idx_arr(scope, ctx, 4))
        .is_some_and(|live| live.length() > 0)
}

/// W3C Resize Observer §4.2 ("Update the rendering" step):
/// Runs directly after `requestAnimationFrame` callbacks in `cb_raf_frame`,
/// iterating depth-limited observation broadcasts until no active observations
/// remain deeper than `depth`, dispatching the loop error notification and
/// scheduling the next frame if skipped observations exist.
pub(crate) fn deliver_resize_observations_on_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(ctx) = ro_ctx(scope, global) else {
        return;
    };
    // Prevent re-entrancy (e.g. if error handler synchronously triggers layout).
    if crate::webidl::core::v8_util::idx_bool(scope, ctx, 6) {
        return;
    }
    let Some(live) = idx_arr(scope, ctx, 4) else {
        return;
    };
    if live.length() == 0 {
        return;
    }
    let stamp_start =
        crate::webidl::dom::intersection_api::observer_cache::current_io_stamp(scope, global);
    let mut any_iframe_obs = false;
    if !stamp_start.is_empty() {
        for i in 0..live.length() {
            if let Some(ro) = idx_obj(scope, live, i)
                && ro_has_iframe_target(scope, ro)
            {
                any_iframe_obs = true;
                break;
            }
        }
        if !any_iframe_obs
            && crate::webidl::core::v8_util::idx_str(scope, ctx, 7).as_deref()
                == Some(stamp_start.as_str())
        {
            return;
        }
    }
    ctx.set_index(scope, 6, v8::Boolean::new(scope, true).into());

    let mut depth: usize = 0;
    let mut has_skipped = false;
    let mut pass_cache = RoPassCache::default();

    for iter in 0..64 {
        if scope.is_execution_terminating() {
            break;
        }
        has_skipped = false;
        let mut obs_snap = Vec::with_capacity(live.length() as usize);
        for i in 0..live.length() {
            if let Some(ro) = idx_obj(scope, live, i) {
                obs_snap.push(ro);
            }
        }
        // Gather active vs skipped observations at `depth`.
        let mut pending_deliveries: Vec<(Local<v8::Object>, Vec<Local<v8::Object>>)> = Vec::new();
        for ro in obs_snap {
            if !prop_bool(scope, ro, "_connected") {
                continue;
            }
            if iter == 0
                && !stamp_start.is_empty()
                && !ro_has_iframe_target(scope, ro)
                && ro_get_last_stamp(scope, ro) == stamp_start
            {
                continue;
            }
            let Some(targets) = prop_set(scope, ro, "_targets") else {
                continue;
            };
            if targets.size() == 0 {
                continue;
            }
            let sent = prop_obj(scope, ro, "_sent");
            let boxes = prop_obj(scope, ro, "_boxes");
            let arr = targets.as_array(scope);
            let mut active = Vec::new();
            for i in 0..arr.length() {
                let Some(el) = idx_obj(scope, arr, i) else {
                    continue;
                };
                if !crate::webidl::dom::intersection_geom::is_resize_target_changed(
                    scope,
                    global,
                    sent,
                    boxes,
                    el,
                    &mut pass_cache,
                ) {
                    continue;
                }
                let td = calculate_node_depth(scope, el);
                if td > depth {
                    active.push(el);
                } else {
                    has_skipped = true;
                }
            }
            if !active.is_empty() {
                pending_deliveries.push((ro, active));
            }
        }
        if pending_deliveries.is_empty() {
            break;
        }

        // Broadcast active observations and track shallowest target depth.
        let mut shallowest = usize::MAX;
        for (ro, active_targets) in pending_deliveries {
            if scope.is_execution_terminating() {
                break;
            }
            if !prop_bool(scope, ro, "_connected") {
                continue;
            }
            let sent = prop_obj(scope, ro, "_sent");
            let boxes = prop_obj(scope, ro, "_boxes");
            let records = v8::Array::new(scope, 0);
            let mut count = 0u32;
            for target in active_targets {
                let td = calculate_node_depth(scope, target);
                if td < shallowest {
                    shallowest = td;
                }
                if let Some(entry) = crate::webidl::dom::intersection_geom::build_resize_entry(
                    scope,
                    global,
                    ctx,
                    sent,
                    boxes,
                    target,
                    &mut pass_cache,
                ) {
                    records.set_index(scope, count, entry.into());
                    count += 1;
                }
            }
            if count == 0 {
                continue;
            }
            if let Some(cb) = prop_fn(scope, ro, "_callback") {
                let cb_win = crate::webidl::iframe::iframe_context::object_iframe_win(
                    scope,
                    global,
                    cb.into(),
                );
                let is_xo = cb_win.is_some_and(|w| {
                    crate::webidl::iframe::iframe_context::is_win_xo_or_sb(scope, w)
                });
                let next_incumbent: Local<v8::Value> = cb_win
                    .map(Into::into)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let saved = crate::webidl::iframe::iframe_nav::swap_incumbent_window(
                    scope,
                    global,
                    next_incumbent,
                );
                let uncaught = {
                    let _xo_guard = crate::realm_state::enter_xo_child_guard(scope, is_xo);
                    v8::tc_scope!(let tc, scope);
                    let _ = cb.call(tc, ro.into(), &[records.into(), ro.into()]);
                    if tc.has_caught() {
                        let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                        let g = v8::Global::new(tc, exc);
                        diting_runtime::tc_reset_safe!(tc);
                        Some(g)
                    } else {
                        None
                    }
                };
                crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, saved);
                if let Some(exc_g) = uncaught {
                    let exc = Local::new(scope, exc_g);
                    report_ro_callback_exception(scope, global, cb, exc);
                }
            }
        }
        depth = shallowest;
        // Callbacks may mutate DOM/styles; clear layout cache before next gather pass.
        pass_cache.clear();
    }

    ctx.set_index(scope, 6, v8::Boolean::new(scope, false).into());

    if has_skipped && !scope.is_execution_terminating() {
        ctx.set_index(scope, 7, v8::String::empty(scope).into());
        deliver_ro_loop_error(scope, global);
        crate::webidl::core::runtime_shims::ensure_raf_scheduled(scope, global);
    } else if !scope.is_execution_terminating() {
        let stamp_end =
            crate::webidl::dom::intersection_api::observer_cache::current_io_stamp(scope, global);
        if !stamp_end.is_empty() {
            let mut end_has_iframe = false;
            for i in 0..live.length() {
                if let Some(ro) = idx_obj(scope, live, i) {
                    if ro_has_iframe_target(scope, ro) {
                        end_has_iframe = true;
                    } else {
                        ro_set_last_stamp(scope, ro, &stamp_end);
                    }
                }
            }
            if !end_has_iframe {
                let sv = v8_str(scope, &stamp_end);
                ctx.set_index(scope, 7, sv.into());
            } else {
                ctx.set_index(scope, 7, v8::String::empty(scope).into());
            }
        } else {
            ctx.set_index(scope, 7, v8::String::empty(scope).into());
        }
    }
}

webidl_cb!(pub(crate) fn cb_ro_ctor(scope, args) {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let targets = v8::Set::new(scope);
    let pending = v8::Set::new(scope);
    let tv = v8::Boolean::new(scope, true);
    let fv = v8::Boolean::new(scope, false);
    let z = v8::Integer::new(scope, 0);
    for (k, v) in [
        ("_callback", args.get(0)),
        ("_targets", targets.into()),
        ("_connected", tv.into()),
        ("_fireCount", z.into()),
        ("_pending", pending.into()),
        ("_queued", fv.into()),
        ("_burstArmed", fv.into()),
    ] {
        let ks = v8_str(scope, k);
        this.set(scope, ks.into(), v);
    }
    let sent = v8::Map::new(scope);
    let k = v8_str(scope, "_sent");
    this.set(scope, k.into(), sent.into());
    let boxes = v8::Map::new(scope);
    let k = v8_str(scope, "_boxes");
    this.set(scope, k.into(), boxes.into());
    call_hide_own(scope, global, this.into());
});

fn ro_fire_batch(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    targets: &[Local<v8::Object>],
    pass_cache: &mut RoPassCache,
) -> bool {
    if targets.is_empty() {
        return false;
    }
    let ck = v8_str(scope, "_connected");
    if !this
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return false;
    }
    let global = scope.get_current_context().global(scope);
    let Some(ctx) = ro_ctx(scope, global) else {
        return false;
    };
    let sent = prop_obj(scope, this, "_sent");
    let boxes = prop_obj(scope, this, "_boxes");
    let records = v8::Array::new(scope, 0);
    let mut count = 0u32;
    for &target in targets {
        if let Some(entry) = crate::webidl::dom::intersection_geom::build_resize_entry(
            scope, global, ctx, sent, boxes, target, pass_cache,
        ) {
            records.set_index(scope, count, entry.into());
            count += 1;
        }
    }
    if count == 0 {
        return false;
    }
    let Some(cb) = prop_fn(scope, this, "_callback") else {
        return false;
    };
    v8::tc_scope!(let tc, scope);
    let _ = cb.call(tc, this.into(), &[records.into(), this.into()]);
    if tc.has_caught() {
        let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
        diting_runtime::tc_reset_safe!(tc);
        report_ro_callback_exception(tc, global, cb, exc);
    }
    true
}

webidl_cb!(pub(crate) fn cb_ro_fire_for(scope, args) {
    if let Some(arr) = as_arr(args.get(0)) {
        const MAX_RO_BATCH: u32 = 65_536;
        let len = arr.length().min(MAX_RO_BATCH);
        let mut batch = Vec::with_capacity(len.min(4096) as usize);
        for i in 0..len {
            if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                break;
            }
            if let Some(el) = idx_obj(scope, arr, i) {
                batch.push(el);
            }
        }
        let mut pass_cache = RoPassCache::default();
        let _ = ro_fire_batch(scope, args.this(), &batch, &mut pass_cache);
    }
});

webidl_cb!(pub(crate) fn cb_ro_observe(scope, args) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "ResizeObserver",
        "observe",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "ResizeObserver") {
        illegal_invocation(scope);
        return;
    }
    const PRE: &str = "Failed to execute 'observe' on 'ResizeObserver'";
    let arg0 = args.get(0);
    if !is_instance_of_global(scope, global, arg0, "Element") {
        throw_type_error(
            scope,
            &format!("{PRE}: parameter 1 is not of type 'Element'."),
        );
        return;
    }
    let Some(el) = as_obj(arg0) else {
        return;
    };
    let Some(opt) = parse_optional_dict(scope, args.get(1), "ResizeObserverOptions", PRE) else {
        return;
    };
    let mut box_mode = "content-box".to_string();
    if let Some(o) = opt {
        let bk = v8_str(scope, "box");
        let Some(bv) = o.get(scope, bk.into()) else {
            return;
        };
        if !bv.is_undefined() {
            let Some(bs) = bv.to_string(scope) else {
                return;
            };
            let s = bs.to_rust_string_lossy(scope);
            if !matches!(
                s.as_str(),
                "content-box" | "border-box" | "device-pixel-content-box"
            ) {
                throw_type_error(
                    scope,
                    &format!("{PRE}: Failed to read the 'box' property from 'ResizeObserverOptions': The provided value '{s}' is not a valid enum value of type ResizeObserverBoxOptions."),
                );
                return;
            }
            box_mode = s;
        }
    }

    let ck = v8_str(scope, "_connected");
    let tv = v8::Boolean::new(scope, true);
    this.set(scope, ck.into(), tv.into());
    let Some(targets) = prop_set(scope, this, "_targets") else {
        return;
    };
    let already = targets.has(scope, el.into()) == Some(true);
    let boxes_map = prop_obj(scope, this, "_boxes").and_then(as_map);
    if already {
        let same_box = boxes_map
            .and_then(|m| m.get(scope, el.into()))
            .filter(|v| v.is_string())
            .is_some_and(|v| v.to_rust_string_lossy(scope) == box_mode);
        if same_box {
            return;
        }
        // Per W3C Resize Observer §3.2: re-observing with a different `box`
        // replaces the observation and resets last-reported size.
        if let Some(sent) = prop_obj(scope, this, "_sent") {
            let _ = call_method(scope, sent, "delete", &[el.into()]);
        }
        let _ = targets.delete(scope, el.into());
    }
    let _ = targets.add(scope, el.into());
    if let Some(boxes) = boxes_map {
        let bsv = v8_str(scope, &box_mode);
        let _ = boxes.set(scope, el.into(), bsv.into());
    }
    ro_set_last_stamp(scope, this, "");
    ro_clear_clean_stamp(scope, global);
    if is_node_in_other_doc(scope, global, el) {
        ro_set_iframe_target(scope, this, true);
    }
    ensure_ro_live(scope, global, this);
    ensure_ro_mo_wired(scope, global, Some(el));
    crate::webidl::core::runtime_shims::ensure_raf_scheduled(scope, global);
});

webidl_cb!(pub(crate) fn cb_ro_unobserve(scope, args) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "ResizeObserver",
        "unobserve",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "ResizeObserver") {
        illegal_invocation(scope);
        return;
    }
    let el = args.get(0);
    if !is_instance_of_global(scope, global, el, "Element") {
        throw_type_error(
            scope,
            "Failed to execute 'unobserve' on 'ResizeObserver': parameter 1 is not of type 'Element'.",
        );
        return;
    }
    let mut empty_now = false;
    if let Some(targets) = prop_set(scope, this, "_targets") {
        let _ = targets.delete(scope, el);
        empty_now = targets.size() == 0;
    }
    if let Some(pending) = prop_set(scope, this, "_pending") {
        let _ = pending.delete(scope, el);
    }
    for wm_name in ["_sent", "_boxes"] {
        if let Some(wm) = prop_obj(scope, this, wm_name) {
            let _ = call_method(scope, wm, "delete", &[el]);
        }
    }
    if empty_now {
        ro_set_iframe_target(scope, this, false);
        remove_ro_live(scope, global, this);
    }
});

webidl_cb!(pub(crate) fn cb_ro_disconnect(scope, global, args) {
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "ResizeObserver") {
        illegal_invocation(scope);
        return;
    }
    let ck = v8_str(scope, "_connected");
    this.set(scope, ck.into(), v8::Boolean::new(scope, false).into());
    if let Some(targets) = prop_set(scope, this, "_targets") {
        targets.clear();
    }
    if let Some(pending) = prop_set(scope, this, "_pending") {
        pending.clear();
    }
    for m_name in ["_sent", "_boxes"] {
        let m = v8::Map::new(scope);
        let k = v8_str(scope, m_name);
        this.set(scope, k.into(), m.into());
    }
    ro_set_last_stamp(scope, this, "");
    ro_set_iframe_target(scope, this, false);
    remove_ro_live(scope, global, this);
});

pub fn install_resize_observer(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };

    // ResizeObserverEntry (prototype getters over v8::Private, zero own properties)
    let Some((e_ctor, ep)) = build_iface(
        scope,
        global,
        "ResizeObserverEntry",
        0,
        cb_roe_illegal_ctor,
        None,
    ) else {
        return;
    };
    for (i, &m) in ROE_PROPS.iter().enumerate() {
        let iv: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
        if let Some(gf) = make_native_fn(scope, cb_roe_get, &format!("get {m}"), 0, Some(iv)) {
            let fk: Local<Name> = v8_str(scope, m).into();
            define_win_acc(scope, &h, ep, fk, Some(gf), None, true, true);
        }
    }
    seal_iface(scope, e_ctor, ep);

    // ResizeObserverSize (prototype getters over v8::Private)
    let Some((s_ctor, sp)) = build_iface(
        scope,
        global,
        "ResizeObserverSize",
        0,
        cb_ros_illegal_ctor,
        None,
    ) else {
        return;
    };
    for (i, &m) in ROS_PROPS.iter().enumerate() {
        let iv: Local<v8::Value> = v8::Integer::new(scope, 100 + i as i32).into();
        if let Some(gf) = make_native_fn(scope, cb_roe_get, &format!("get {m}"), 0, Some(iv)) {
            let fk: Local<Name> = v8_str(scope, m).into();
            define_win_acc(scope, &h, sp, fk, Some(gf), None, true, true);
        }
    }
    seal_iface(scope, s_ctor, sp);

    // Context array: [ep, null, sp, null, live_arr, null, in_delivery, last_clean_stamp]
    let nul: Local<v8::Value> = v8::null(scope).into();
    let ctx = v8::Array::new(scope, 8);
    ctx.set_index(scope, 0, ep.into());
    ctx.set_index(scope, 1, nul);
    ctx.set_index(scope, 2, sp.into());
    ctx.set_index(scope, 3, nul);
    ctx.set_index(scope, 4, v8::Array::new(scope, 0).into());
    ctx.set_index(scope, 5, nul);
    ctx.set_index(scope, 6, v8::Boolean::new(scope, false).into());
    ctx.set_index(scope, 7, v8::String::empty(scope).into());
    let ck = v8_str(scope, "diting#g:ro_ctx");
    let sym = v8::Private::for_api(scope, Some(ck));
    let _ = global.set_private(scope, sym, ctx.into());

    let Some(ctor) = make_ctor(scope, cb_ro_ctor, "ResizeObserver", 1, None) else {
        return;
    };
    let pk = v8_str(scope, "prototype");
    if let Some(proto) = ctor.get(scope, pk.into()).and_then(as_obj) {
        for (name, cb, len) in [
            ("_fireFor", cb_ro_fire_for as RawCb, 1),
            ("observe", cb_ro_observe as RawCb, 1),
            ("unobserve", cb_ro_unobserve as RawCb, 1),
            ("disconnect", cb_ro_disconnect as RawCb, 0),
        ] {
            if let Some(f) = make_native_fn(scope, cb, name, len, None) {
                let k = v8_str(scope, name);
                let _ = proto.define_own_property(
                    scope,
                    k.into(),
                    f.into(),
                    PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }
    let gk = v8_str(scope, "ResizeObserver");
    global.set(scope, gk.into(), ctor.into());
}
