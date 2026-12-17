//! Native WebIDL `IntersectionObserver` & `IntersectionObserverEntry` (Phase C3b).
//! Replaces `platform/intersection.impl.js`.

use super::convert::{fail, illegal_invocation};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::intersection_geom::{
    build_root_clip_context, elem_overflow_clip_box, evaluate_target_intersection,
    flat_tree_parent, make_rect_init, parse_io_init, ro_rect, ClipBox,
};
use super::value_families::{
    build_iface, call_method, define_method_on, is_instance_of_global, object_create,
    parse_optional_dict, reflect_construct, require_args, require_new, seal_iface,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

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

type AncestorClipEval = (bool, Option<ClipBox>, Option<(f64, f64, f64, f64)>);

/// Per-observer-pass memoization for shared ancestor chains (valid while
/// computing a batch of targets before any user JS callback mutates the DOM).
#[derive(Default)]
pub(super) struct IoPassCache {
    display_none_chain: std::collections::HashMap<i32, bool>,
    ancestors: std::collections::HashMap<i32, AncestorClipEval>,
}

impl IoPassCache {
    pub(super) fn has_display_none_chain(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
        el: Local<'_, v8::Object>,
    ) -> bool {
        let mut visited = Vec::new();
        let mut cur = Some(el);
        let mut result = false;
        for _ in 0..4096 {
            let Some(node) = cur else {
                break;
            };
            if scope.is_execution_terminating() {
                return false;
            }
            if let Some(id) = super::domcore_node_d2::nid_i32(scope, node) {
                if let Some(&cached) = self.display_none_chain.get(&id) {
                    result = cached;
                    break;
                }
                visited.push(id);
            }
            if super::font_presence_d1l::display_none_rust(scope, global, node) {
                result = true;
                break;
            }
            cur = flat_tree_parent(scope, node);
        }
        for id in visited {
            self.display_none_chain.insert(id, result);
        }
        result
    }

    pub(super) fn eval_ancestor_clip(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<v8::Object>,
        anc: Local<v8::Object>,
    ) -> AncestorClipEval {
        let anc_nid = super::domcore_node_d2::nid_i32(scope, anc);
        if let Some(cached) = anc_nid.and_then(|id| self.ancestors.get(&id).copied()) {
            return cached;
        }
        let deg = super::intersection_proj_d2::has_degenerate_3d_transform(scope, global, anc);
        let (cb_opt, cp) = if deg {
            (None, None)
        } else if let Some(cb) = elem_overflow_clip_box(scope, global, anc) {
            let cp = super::intersection_proj_d2::elem_clip_path_bbox(
                scope, global, anc, cb.x, cb.y, cb.w, cb.h,
            );
            (Some(cb), cp)
        } else {
            (None, None)
        };
        let entry = (deg, cb_opt, cp);
        if let Some(id) = anc_nid {
            self.ancestors.insert(id, entry);
        }
        entry
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FireMode {
    Initial,
    ChangedOnly,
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
    let ck = v8::String::new(scope, "connected").unwrap();
    if !st
        .get(scope, ck.into())
        .is_some_and(|v| v.boolean_value(scope))
        || targets.is_empty()
    {
        return;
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

    let root_ctx = build_root_clip_context(scope, global, st);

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
    let now_ms = now_time.number_value(scope).unwrap_or(0.0);

    let records = v8::Array::new(scope, 0);
    let mut rec_count = 0u32;

    let tvk = v8::String::new(scope, "trackVisibility").unwrap();
    let is_vis = st
        .get(scope, tvk.into())
        .is_some_and(|v| v.boolean_value(scope));
    let dk = v8::String::new(scope, "delay").unwrap();
    let delay_ms = st
        .get(scope, dk.into())
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    let ltk = v8::String::new(scope, "lastTimes").unwrap();
    let last_times_wm = st
        .get(scope, ltk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let pend_k = v8::String::new(scope, "pending").unwrap();
    let pend_set = st
        .get(scope, pend_k.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok());
    let mut min_wait_ms: Option<f64> = None;
    let mut pass_cache = IoPassCache::default();

    for &target in targets {
        if scope.is_execution_terminating() {
            return;
        }
        let Ok(to) = Local::<v8::Object>::try_from(target) else {
            continue;
        };
        let prev_key = wm_get(scope, sent_wm, target)
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope));
        if is_initial && prev_key.is_some() {
            continue;
        }
        let tg = evaluate_target_intersection(scope, global, &root_ctx, to, &mut pass_cache);
        if !tg.active && prev_key.is_none() {
            // W3C IO §3.2.8 & issue #457: skip initial notification when the
            // target is disconnected or uses the implicit root in an inactive
            // document; an explicit root observing a connected target in a
            // different document still emits a non-intersecting entry.
            let conn_k = v8::String::new(scope, "isConnected").unwrap();
            let is_conn = to
                .get(scope, conn_k.into())
                .is_some_and(|v| v.boolean_value(scope));
            if root_ctx.root_el.is_none() || !is_conn {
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
            super::intersection_proj_d2::evaluate_target_visibility(
                scope, global, to, tg.ix0, tg.iy0, tg.iw, tg.ih,
            )
        } else {
            false
        };
        let key_str = format!(
            "{}:{}:{}",
            u8::from(is_intersecting),
            crossed,
            u8::from(target_visible)
        );
        if !is_initial && prev_key.as_deref() == Some(key_str.as_str()) {
            continue;
        }
        if !is_initial && delay_ms > 0.0 && prev_key.is_some() {
            if let Some(lt_wm) = last_times_wm {
                if let Some(prev_t) =
                    wm_get(scope, lt_wm, target).and_then(|v| v.number_value(scope))
                {
                    let elapsed = now_ms - prev_t;
                    if elapsed < delay_ms {
                        let rem = (delay_ms - elapsed).max(1.0);
                        min_wait_ms = Some(min_wait_ms.map_or(rem, |m| m.min(rem)));
                        continue;
                    }
                }
            }
        }
        let kv: Local<v8::Value> = v8::String::new(scope, &key_str).unwrap().into();
        wm_set(scope, sent_wm, target, kv);
        if let Some(lt_wm) = last_times_wm {
            wm_set(scope, lt_wm, target, now_time);
        }
        if let Some(ps) = pend_set {
            let _ = ps.delete(scope, target);
        }

        let Some(entry) = object_create(scope, ep) else {
            continue;
        };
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
        let root_ro = ro_rect(scope, global, root_b.into());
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
        wm_set(scope, eslots, entry.into(), vals.into());
        records.set_index(scope, rec_count, entry.into());
        rec_count += 1;
    }

    if let Some(wait_ms) = min_wait_ms {
        let bk = v8::String::new(scope, "burstScheduled").unwrap();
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
                let stk = v8::String::new(scope, "setTimeout").unwrap();
                if let Some(st_fn) = global
                    .get(scope, stk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let ms_v = v8::Number::new(scope, wait_ms.ceil() + 2.0);
                    let _ = st_fn.call(scope, global.into(), &[cb.into(), ms_v.into()]);
                }
            }
        }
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
    let dek = v8::String::new(scope, "documentElement").unwrap();
    let bk = v8::String::new(scope, "body").unwrap();
    let Some(doc) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(root_node) = doc
        .get(scope, dek.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            doc.get(scope, bk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })
    else {
        return;
    };
    if wm_get(scope, wired_wm, root_node.into()).is_some_and(|v| !v.is_undefined()) {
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
    let at = v8::String::new(tc, "attributes").unwrap();
    let sub = v8::String::new(tc, "subtree").unwrap();
    let t: Local<v8::Value> = v8::Boolean::new(tc, true).into();
    let _ = opts.set(tc, cl.into(), t);
    let _ = opts.set(tc, at.into(), t);
    let _ = opts.set(tc, sub.into(), t);
    let _ = call_method(tc, mo, "observe", &[root_node.into(), opts.into()]);
    wm_set(tc, wired_wm, root_node.into(), t);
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

    let Some(init) = parse_io_init(scope, global, opt, PRE) else {
        return;
    };
    let delay = init.delay;
    let root = init.root;
    let root_margin = init.root_margin;
    let scroll_margin = init.scroll_margin;
    let thresholds = init.thresholds;
    let track_visibility = init.track_visibility;

    let Some(self_v) = reflect_construct(scope, global, "Object", &[], args.new_target()) else {
        return;
    };
    let Some(sent_wm) = new_weak_map(scope, global) else {
        return;
    };
    let Some(last_times_wm) = new_weak_map(scope, global) else {
        return;
    };
    let ths_arr = v8::Array::new(scope, thresholds.len() as i32);
    for (i, &t) in thresholds.iter().enumerate() {
        ths_arr.set_index(scope, i as u32, v8::Number::new(scope, f64::from(t)).into());
    }
    let st = v8::Object::new(scope);
    let pairs: [(&str, Local<v8::Value>); 15] = [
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
        ("lastTimes", last_times_wm.into()),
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
    let bk = v8::String::new(scope, "burstScheduled").unwrap();
    let _ = st.set(scope, bk.into(), v8::Boolean::new(scope, false).into());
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

unsafe extern "C" fn cb_io_refire_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Ok(ctx_arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    ctx_arr.set_index(scope, 5, v8::Boolean::new(scope, false).into());
    if scope.is_execution_terminating() {
        return;
    }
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
        if scope.is_execution_terminating() {
            return;
        }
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
    schedule_io_refire(scope, ctx_arr);
}

fn schedule_io_refire(scope: &mut v8::PinScope<'_, '_>, ctx_arr: Local<v8::Array>) {
    if scope.is_execution_terminating() {
        return;
    }
    if ctx_arr
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .is_none_or(|a| a.length() == 0)
    {
        return;
    }
    if ctx_arr
        .get_index(scope, 5)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    ctx_arr.set_index(scope, 5, v8::Boolean::new(scope, true).into());
    let Some(cb) = v8::Function::builder_raw(cb_io_refire_microtask)
        .data(ctx_arr.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    else {
        ctx_arr.set_index(scope, 5, v8::Boolean::new(scope, false).into());
        return;
    };
    // W3C IntersectionObserver §3.2 ("Update intersection observations steps"):
    // schedule mutation/scroll rechecks on a macrotask turn rather than inside
    // the same microtask checkpoint. A microtask re-entry loop pinned
    // `MicrotaskQueue::PerformCheckpoint` across dozens of SPA render mutations,
    // starving Tokio's I/O reactor (`op_fetch_url`) and timeouts.
    let global = scope.get_current_context().global(scope);
    let stk = v8::String::new(scope, "setTimeout").unwrap();
    if let Some(st_fn) = global
        .get(scope, stk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let zero = v8::Integer::new(scope, 0);
        if st_fn
            .call(scope, global.into(), &[cb.into(), zero.into()])
            .is_some()
        {
            return;
        }
    }
    if let Some(resolver) = v8::PromiseResolver::new(scope) {
        let _ = resolver.resolve(scope, v8::undefined(scope).into());
        let _ = resolver.get_promise(scope).then(scope, cb);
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
        1,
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
    super::geometry_utils_d2::install_geometry_utils(scope, global);
}

fn svg_attr_len(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    name: &str,
    basis: f64,
) -> Option<f64> {
    let k = v8::String::new(scope, name).unwrap();
    let s = call_method(scope, el, "getAttribute", &[k.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))?;
    let t = s.trim();
    if let Some(p) = t.strip_suffix('%') {
        p.trim().parse::<f64>().ok().map(|v| basis * v / 100.0)
    } else {
        t.strip_suffix("px").unwrap_or(t).trim().parse::<f64>().ok()
    }
}

pub(super) fn svg_elem_vp_rect(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    tag: &str,
) -> Option<(f64, f64, f64, f64)> {
    let mut anc = Vec::new();
    let mut cur = super::intersection_geom::flat_tree_parent(scope, el);
    let mut root_box = None;
    for _ in 0..32 {
        let Some(p) = cur else { break };
        let pt = super::blob_form_d1e::get_prop(scope, p, "localName")
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        if pt == "svg" {
            if let Some(ro) = call_method(scope, p, "getBoundingClientRect", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let (sx, sy, sw, sh) = super::intersection_geom::rect_nums(scope, ro);
                if sw > 0.0 || sh > 0.0 {
                    root_box = Some((sx, sy, sw, sh));
                    break;
                }
            }
            anc.push(p);
        }
        cur = super::intersection_geom::flat_tree_parent(scope, p);
    }
    let (mut bx, mut by, mut bw, mut bh) = root_box?;
    for p in anc.into_iter().rev() {
        bx += svg_attr_len(scope, p, "x", bw).unwrap_or(0.0);
        by += svg_attr_len(scope, p, "y", bh).unwrap_or(0.0);
        bw = svg_attr_len(scope, p, "width", bw).unwrap_or(bw);
        bh = svg_attr_len(scope, p, "height", bh).unwrap_or(bh);
    }
    if tag == "circle" {
        let cx = svg_attr_len(scope, el, "cx", bw).unwrap_or(0.0);
        let cy = svg_attr_len(scope, el, "cy", bh).unwrap_or(0.0);
        let r = svg_attr_len(scope, el, "r", bw).unwrap_or(0.0);
        return (r > 0.0).then_some((bx + cx - r, by + cy - r, 2.0 * r, 2.0 * r));
    }
    let x = svg_attr_len(scope, el, "x", bw).unwrap_or(0.0);
    let y = svg_attr_len(scope, el, "y", bh).unwrap_or(0.0);
    let w = svg_attr_len(scope, el, "width", bw).unwrap_or(0.0);
    let h = svg_attr_len(scope, el, "height", bh).unwrap_or(0.0);
    if w > 0.0 || h > 0.0 {
        return Some((bx + x, by + y, w.max(1.0), h.max(1.0)));
    }
    if matches!(tag, "g" | "text" | "tspan" | "path" | "polygon" | "svg") {
        let qk = v8::String::new(
            scope,
            "rect,image,foreignObject,circle,ellipse,polygon,path",
        )
        .unwrap();
        let first_w = call_method(scope, el, "querySelector", &[qk.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|ch| {
                let cw = svg_attr_len(scope, ch, "width", bw).unwrap_or(0.0);
                let chh = svg_attr_len(scope, ch, "height", bh).unwrap_or(0.0);
                let cx = svg_attr_len(scope, ch, "x", bw).unwrap_or(0.0);
                let cy = svg_attr_len(scope, ch, "y", bh).unwrap_or(0.0);
                (cw > 0.0 || chh > 0.0).then_some((bx + cx, by + cy, cw.max(1.0), chh.max(1.0)))
            });
        return Some(first_w.unwrap_or((bx + x, by + y, bw.clamp(1.0, 10.0), bh.clamp(1.0, 10.0))));
    }
    None
}

pub(super) fn box_reflect_rect(
    raw: &str,
    base: (f64, f64, f64, f64),
) -> Option<(f64, f64, f64, f64)> {
    let mut parts = raw.split_whitespace();
    let dir = parts.next()?.to_ascii_lowercase();
    let off = parts
        .next()
        .and_then(|t| super::intersection_proj_d2::parse_len_pct(t, 0.0))
        .unwrap_or(0.0);
    let w = base.2 - base.0;
    let h = base.3 - base.1;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    match dir.as_str() {
        "below" => Some((base.0, base.3 + off, base.2, base.3 + off + h)),
        "above" => Some((base.0, base.1 - off - h, base.2, base.1 - off)),
        "right" => Some((base.2 + off, base.1, base.2 + off + w, base.3)),
        "left" => Some((base.0 - off - w, base.1, base.0 - off, base.3)),
        _ => None,
    }
}

pub(super) fn matched_box_reflect(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cs: Local<'_, v8::Object>,
) -> String {
    let v = super::intersection_geom::cs_str(scope, cs, "-webkit-box-reflect");
    if !v.is_empty() && v != "none" {
        return v;
    }
    if let Some(st) = super::blob_form_d1e::get_prop(scope, el, "style")
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let pk = v8::String::new(scope, "-webkit-box-reflect").unwrap();
        if let Some(sv) = call_method(scope, st, "getPropertyValue", &[pk.into()])
            .filter(|x| x.is_string())
            .map(|x| x.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty() && s != "none")
        {
            return sv;
        }
    }
    let Some(sheets) = super::blob_form_d1e::get_prop(scope, doc, "styleSheets")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return String::new();
    };
    let slen = super::blob_form_d1e::get_prop(scope, sheets, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(32);
    let pk = v8::String::new(scope, "-webkit-box-reflect").unwrap();
    for si in 0..slen {
        let Some(sh) = sheets
            .get_index(scope, si)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(rules) = super::blob_form_d1e::get_prop(scope, sh, "cssRules")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let rlen = super::blob_form_d1e::get_prop(scope, rules, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(128);
        for ri in 0..rlen {
            let Some(rule) = rules
                .get_index(scope, ri)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let Some(rst) = super::blob_form_d1e::get_prop(scope, rule, "style")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let rv = call_method(scope, rst, "getPropertyValue", &[pk.into()])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if rv.is_empty() || rv == "none" {
                continue;
            }
            if let Some(sel) = super::blob_form_d1e::get_prop(scope, rule, "selectorText")
                .filter(|v| v.is_string())
            {
                v8::tc_scope!(let tc, scope);
                if call_method(tc, el, "matches", &[sel]).is_some_and(|v| v.boolean_value(tc)) {
                    return rv;
                }
            }
        }
    }
    String::new()
}
