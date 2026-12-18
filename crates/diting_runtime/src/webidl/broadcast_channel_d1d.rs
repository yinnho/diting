//! Native Rust implementations of `ResizeObserver` and origin/`StorageKey`-partitioned
//! `BroadcastChannel` (split out of `async_shims_d1d.rs`).

use super::async_shims_d1d::{call_acc_helper, call_def_hidden, call_hide_own};
use super::blob_form_d1e::{call_global, call_method, get_prop, v8_str};
use super::convert::{fail, illegal_invocation, throw_dom_exception, throw_type_error};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot as alloc_win_slot, define_accessor as define_win_acc, make_native_fn,
    read_patch_slot as read_win_slot, wm_get, wm_set, RawCb,
};
use super::intersection_api::observer_cache::{
    current_ro_stamp, is_node_in_other_doc, RoPassCache,
};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{alloc_patch_slot, new_wm, read_patch_slot};
use super::value_families::{build_iface, is_instance_of_global, parse_optional_dict, seal_iface};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

// ---------------------------------------------------------------------------
// 3. resize_observer.js (ResizeObserver + ResizeObserverEntry + ResizeObserverSize)
// ---------------------------------------------------------------------------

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
    let k = v8_str(scope, "__diting_ro_ctx");
    let sym = v8::Private::for_api(scope, Some(k));
    global
        .get_private(scope, sym)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

fn ro_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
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

pub(super) unsafe extern "C" fn cb_roe_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let pre = if args.is_construct_call() {
        Some("Failed to construct 'ResizeObserverEntry'")
    } else {
        None
    };
    fail(scope, "Illegal constructor", pre);
}

pub(super) unsafe extern "C" fn cb_ros_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let pre = if args.is_construct_call() {
        Some("Failed to construct 'ResizeObserverSize'")
    } else {
        None
    };
    fail(scope, "Illegal constructor", pre);
}

pub(super) unsafe extern "C" fn cb_roe_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(data) =
        read_win_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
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

pub(super) unsafe extern "C" fn cb_ros_get(info: *const FunctionCallbackInfo) {
    // Same WeakMap-slot getter mechanics as ResizeObserverEntry.
    unsafe { cb_roe_get(info) };
}

fn ensure_ro_live(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    obs: Local<v8::Object>,
) {
    let Some(ctx) = ro_ctx(scope, global) else {
        return;
    };
    let Some(live) = ctx
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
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
    let Some(live) = ctx
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let idx = call_method(scope, live.into(), "indexOf", &[obs.into()])
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if idx >= 0 {
        let iv: Local<v8::Value> = v8::Integer::new(scope, idx).into();
        let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        let _ = call_method(scope, live.into(), "splice", &[iv, one]);
    }
}

fn ensure_ro_mo_wired(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(ctx) = ro_ctx(scope, global) else {
        return;
    };
    let Some(wired_wm) = ctx
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(root_node) = get_prop(scope, doc, "documentElement")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, doc, "body").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })
    else {
        return;
    };
    if wm_get(scope, wired_wm, root_node.into()).is_some_and(|v| !v.is_undefined()) {
        return;
    }
    let Some(mo_ctor) = get_prop(scope, global, "MutationObserver")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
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
    super::history_mo_d1i::mo_mark_signal_only(tc, mo);
    let opts = v8::Object::new(tc);
    let tr: Local<v8::Value> = v8::Boolean::new(tc, true).into();
    for k in ["attributes", "childList", "characterData", "subtree"] {
        let ks = v8_str(tc, k);
        let _ = opts.set(tc, ks.into(), tr);
    }
    let _ = call_method(tc, mo, "observe", &[root_node.into(), opts.into()]);
    wm_set(tc, wired_wm, root_node.into(), tr);
}

pub(super) unsafe extern "C" fn cb_ro_mo_cb(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    if ctx
        .get_index(scope, 6)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let Some(live) = ctx
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if live.length() == 0 {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let last_clean = ctx
        .get_index(scope, 7)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !last_clean.is_empty() {
        let cur = current_ro_stamp(scope, global);
        if !cur.is_empty() && cur == last_clean {
            return;
        }
    }
    ctx.set_index(scope, 6, v8::Boolean::new(scope, true).into());
    if let Some(cb) = v8::Function::builder_raw(cb_ro_timer)
        .data(ctx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let _ = call_global(scope, global, "requestAnimationFrame", &[cb.into()]);
    }
}

pub(super) unsafe extern "C" fn cb_ro_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
    if let Some(sent) = new_wm(scope, global) {
        let k = v8_str(scope, "_sent");
        this.set(scope, k.into(), sent.into());
    }
    if let Some(boxes) = new_wm(scope, global) {
        let k = v8_str(scope, "_boxes");
        this.set(scope, k.into(), boxes.into());
    }
    call_hide_own(scope, global, this.into());
}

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
    let sent = get_prop(scope, this, "_sent").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let boxes = get_prop(scope, this, "_boxes").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let records = v8::Array::new(scope, 0);
    let mut count = 0u32;
    for &target in targets {
        if let Some(entry) = super::intersection_geom::build_resize_entry(
            scope, global, ctx, sent, boxes, target, pass_cache,
        ) {
            records.set_index(scope, count, entry.into());
            count += 1;
        }
    }
    if count == 0 {
        return false;
    }
    let Some(cb) =
        get_prop(scope, this, "_callback").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return false;
    };
    v8::tc_scope!(let tc, scope);
    let _ = cb.call(tc, this.into(), &[records.into(), this.into()]);
    if tc.has_caught() {
        let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
        tc.reset();
        let rk = v8_str(tc, "__diting_reportUncaughtError");
        if let Some(rf) = global
            .get(tc, rk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let _ = rf.call(tc, global.into(), &[exc]);
        }
    }
    true
}

pub(super) unsafe extern "C" fn cb_ro_fire_for(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(arr) = Local::<v8::Array>::try_from(args.get(0)) {
        const MAX_RO_BATCH: u32 = 65_536;
        let len = arr.length().min(MAX_RO_BATCH);
        let mut batch = Vec::with_capacity(len.min(4096) as usize);
        for i in 0..len {
            if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                break;
            }
            if let Some(el) = arr
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                batch.push(el);
            }
        }
        let mut pass_cache = RoPassCache::default();
        let _ = ro_fire_batch(scope, args.this(), &batch, &mut pass_cache);
    }
}

pub(super) unsafe extern "C" fn cb_ro_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ro) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let qk = v8_str(scope, "_queued");
    let fv = v8::Boolean::new(scope, false);
    ro.set(scope, qk.into(), fv.into());
    let (Some(pending), Some(targets)) = (
        get_prop(scope, ro, "_pending").and_then(|v| Local::<v8::Set>::try_from(v).ok()),
        get_prop(scope, ro, "_targets").and_then(|v| Local::<v8::Set>::try_from(v).ok()),
    ) else {
        return;
    };
    let arr = pending.as_array(scope);
    pending.clear();
    let mut batch = Vec::with_capacity(arr.length() as usize);
    for i in 0..arr.length() {
        if let Some(el) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if targets.has(scope, el.into()) == Some(true) {
                batch.push(el);
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let all_targets = targets.size() == batch.len();
    let stamp_before = if all_targets && !ro_has_iframe_target(scope, ro) {
        current_ro_stamp(scope, global)
    } else {
        String::new()
    };
    let mut pass_cache = RoPassCache::default();
    let fired = ro_fire_batch(scope, ro, &batch, &mut pass_cache);
    if !stamp_before.is_empty() && (!fired || current_ro_stamp(scope, global) == stamp_before) {
        ro_set_last_stamp(scope, ro, &stamp_before);
    }
}

pub(super) unsafe extern "C" fn cb_ro_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    ctx.set_index(scope, 6, v8::Boolean::new(scope, false).into());
    let Some(live) = ctx
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if live.length() == 0 {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let stamp_start = current_ro_stamp(scope, global);
    let last_clean = ctx
        .get_index(scope, 7)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !stamp_start.is_empty() && last_clean == stamp_start {
        return;
    }
    let mut obs_list = Vec::with_capacity(live.length() as usize);
    for i in 0..live.length() {
        if let Some(ro) = live
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            obs_list.push(ro);
        }
    }
    let mut pass_cache = RoPassCache::default();
    let mut cur_stamp = stamp_start.clone();
    let mut any_iframe = false;
    let mut stamp_changed = false;
    for ro in obs_list {
        if scope.is_execution_terminating() {
            return;
        }
        let connected = get_prop(scope, ro, "_connected").is_some_and(|v| v.boolean_value(scope));
        if !connected {
            continue;
        }
        let Some(targets) =
            get_prop(scope, ro, "_targets").and_then(|v| Local::<v8::Set>::try_from(v).ok())
        else {
            continue;
        };
        if targets.size() == 0 {
            continue;
        }
        let has_iframe = ro_has_iframe_target(scope, ro);
        if has_iframe {
            any_iframe = true;
        }
        if !has_iframe && !cur_stamp.is_empty() && ro_get_last_stamp(scope, ro) == cur_stamp {
            continue;
        }
        let arr = targets.as_array(scope);
        let mut batch = Vec::with_capacity(arr.length() as usize);
        for i in 0..arr.length() {
            if let Some(el) = arr
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                batch.push(el);
            }
        }
        let fired = ro_fire_batch(scope, ro, &batch, &mut pass_cache);
        if !has_iframe && !cur_stamp.is_empty() {
            ro_set_last_stamp(scope, ro, &cur_stamp);
        }
        if fired {
            pass_cache.clear();
            let next_stamp = current_ro_stamp(scope, global);
            if next_stamp != stamp_start {
                stamp_changed = true;
            }
            cur_stamp = next_stamp;
        }
    }
    let clean_ok = !any_iframe
        && !stamp_changed
        && !stamp_start.is_empty()
        && current_ro_stamp(scope, global) == stamp_start;
    if clean_ok {
        let sv = v8_str(scope, &stamp_start);
        ctx.set_index(scope, 7, sv.into());
    } else {
        ctx.set_index(scope, 7, v8::String::empty(scope).into());
    }
}

pub(super) unsafe extern "C" fn cb_ro_observe(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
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
    let Ok(el) = Local::<v8::Object>::try_from(arg0) else {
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
    let Some(targets) =
        get_prop(scope, this, "_targets").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let already = targets.has(scope, el.into()) == Some(true);
    if already {
        if let Some(sent) =
            get_prop(scope, this, "_sent").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, sent, "delete", &[el.into()]);
        }
    } else {
        let _ = targets.add(scope, el.into());
    }
    if let Some(boxes) =
        get_prop(scope, this, "_boxes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let bsv = v8_str(scope, &box_mode);
        wm_set(scope, boxes, el.into(), bsv.into());
    }
    if let Some(pending) =
        get_prop(scope, this, "_pending").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = pending.add(scope, el.into());
    }
    ro_set_last_stamp(scope, this, "");
    if let Some(ctx) = ro_ctx(scope, global) {
        ctx.set_index(scope, 7, v8::String::empty(scope).into());
    }
    if is_node_in_other_doc(scope, global, el) {
        ro_set_iframe_target(scope, this, true);
    }
    ensure_ro_live(scope, global, this);
    ensure_ro_mo_wired(scope, global);

    let qk = v8_str(scope, "_queued");
    let already_queued = this
        .get(scope, qk.into())
        .is_some_and(|v| v.boolean_value(scope));
    if !already_queued {
        this.set(scope, qk.into(), tv.into());
        if let Some(res) = v8::PromiseResolver::new(scope) {
            let p = res.get_promise(scope);
            let u = v8::undefined(scope);
            res.resolve(scope, u.into());
            if let Some(cb) = v8::Function::builder_raw(cb_ro_microtask)
                .data(this.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                let _ = p.then(scope, cb);
            }
        }
    }
}

pub(super) unsafe extern "C" fn cb_ro_unobserve(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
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
    if let Some(targets) =
        get_prop(scope, this, "_targets").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = targets.delete(scope, el);
    }
    if let Some(pending) =
        get_prop(scope, this, "_pending").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = pending.delete(scope, el);
    }
    for wm_name in ["_sent", "_boxes"] {
        if let Some(wm) =
            get_prop(scope, this, wm_name).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, wm, "delete", &[el]);
        }
    }
}

pub(super) unsafe extern "C" fn cb_ro_disconnect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "ResizeObserver") {
        illegal_invocation(scope);
        return;
    }
    let ck = v8_str(scope, "_connected");
    this.set(scope, ck.into(), v8::Boolean::new(scope, false).into());
    if let Some(targets) =
        get_prop(scope, this, "_targets").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        targets.clear();
    }
    if let Some(pending) =
        get_prop(scope, this, "_pending").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        pending.clear();
    }
    for wm_name in ["_sent", "_boxes"] {
        if let Some(wm) = new_wm(scope, global) {
            let k = v8_str(scope, wm_name);
            this.set(scope, k.into(), wm.into());
        }
    }
    ro_set_last_stamp(scope, this, "");
    ro_set_iframe_target(scope, this, false);
    remove_ro_live(scope, global, this);
}

pub fn install_resize_observer(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let (Some(entry_wm), Some(size_wm), Some(mo_wm)) = (
        new_wm(scope, global),
        new_wm(scope, global),
        new_wm(scope, global),
    ) else {
        return;
    };

    // ResizeObserverEntry (prototype getters over WeakMap, zero own properties)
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
        let p = v8::Array::new(scope, 2);
        p.set_index(scope, 0, entry_wm.into());
        p.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
        let sl = alloc_win_slot(scope, global, p.into());
        if let Some(gf) = make_native_fn(scope, cb_roe_get, &format!("get {m}"), 0, Some(sl)) {
            let fk: Local<Name> = v8_str(scope, m).into();
            define_win_acc(scope, &h, ep, fk, Some(gf), None, true, true);
        }
    }
    seal_iface(scope, e_ctor, ep);

    // ResizeObserverSize (prototype getters over WeakMap)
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
        let p = v8::Array::new(scope, 2);
        p.set_index(scope, 0, size_wm.into());
        p.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
        let sl = alloc_win_slot(scope, global, p.into());
        if let Some(gf) = make_native_fn(scope, cb_ros_get, &format!("get {m}"), 0, Some(sl)) {
            let fk: Local<Name> = v8_str(scope, m).into();
            define_win_acc(scope, &h, sp, fk, Some(gf), None, true, true);
        }
    }
    seal_iface(scope, s_ctor, sp);

    // Context array: [ep, entry_wm, sp, size_wm, live_arr, mo_wm, raf_queued, last_clean_stamp]
    let ctx = v8::Array::new(scope, 8);
    ctx.set_index(scope, 0, ep.into());
    ctx.set_index(scope, 1, entry_wm.into());
    ctx.set_index(scope, 2, sp.into());
    ctx.set_index(scope, 3, size_wm.into());
    ctx.set_index(scope, 4, v8::Array::new(scope, 0).into());
    ctx.set_index(scope, 5, mo_wm.into());
    ctx.set_index(scope, 6, v8::Boolean::new(scope, false).into());
    ctx.set_index(scope, 7, v8::String::empty(scope).into());
    let ck = v8_str(scope, "__diting_ro_ctx");
    let sym = v8::Private::for_api(scope, Some(ck));
    let _ = global.set_private(scope, sym, ctx.into());

    let Some(ctor) = make_ctor(scope, cb_ro_ctor, "ResizeObserver", 1, None) else {
        return;
    };
    let pk = v8_str(scope, "prototype");
    if let Some(proto) = ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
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
                if matches!(name, "observe" | "unobserve") {
                    super::finalize_ladders::mark_self_arity(
                        scope,
                        f,
                        "ResizeObserver",
                        name,
                        1,
                        false,
                    );
                }
            }
        }
    }
    let gk = v8_str(scope, "ResizeObserver");
    global.set(scope, gk.into(), ctor.into());
}

// ---------------------------------------------------------------------------
// 4. broadcastchannel.js (BroadcastChannel — origin/StorageKey partitioned)
// ---------------------------------------------------------------------------

pub(super) unsafe extern "C" fn cb_bc_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        super::convert::throw_type_error(
            scope,
            "Failed to construct 'BroadcastChannel': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() < 1 {
        super::convert::throw_type_error(
            scope,
            "Failed to construct 'BroadcastChannel': 1 argument required, but only 0 present.",
        );
        return;
    }
    let this = args.this();
    let Some(name_s) = args.get(0).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let name_rust = name_s.to_rust_string_lossy(scope);
    let (origin_s, part_s) = super::clone_worker_d1h::context_partition_key(scope, global);
    let bucket_key = format!("{part_s}\0{name_rust}");
    let bucket_v = v8::String::new(scope, &bucket_key).unwrap();
    let orig_v = v8::String::new(scope, &origin_s).unwrap();
    let inc_v: Local<v8::Value> = super::iframe_nav_d1n::active_incumbent_window(scope, global)
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());

    call_def_hidden(scope, global, this, "_name", name_s.into());
    call_def_hidden(scope, global, this, "_partKey", bucket_v.into());
    call_def_hidden(scope, global, this, "_origin", orig_v.into());
    call_def_hidden(scope, global, this, "_incWin", inc_v);
    let nv = v8::null(scope);
    let fv = v8::Boolean::new(scope, false);
    let k0 = v8::String::new(scope, "onmessage").unwrap();
    let k1 = v8::String::new(scope, "onmessageerror").unwrap();
    let k2 = v8::String::new(scope, "_closed").unwrap();
    this.set(scope, k0.into(), nv.into());
    this.set(scope, k1.into(), nv.into());
    this.set(scope, k2.into(), fv.into());
    let reg_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(reg) =
        read_patch_slot(scope, global, reg_slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let set = match reg
            .get(scope, bucket_v.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        {
            Some(s) => s,
            None => {
                let s = v8::Set::new(scope);
                let _ = reg.set(scope, bucket_v.into(), s.into());
                s
            }
        };
        let _ = set.add(scope, this.into());
    }
    super::worker_port_bc_d1r::on_bc_open(scope, global, reg_slot, &bucket_key);
    call_hide_own(scope, global, this.into());
    let hook_k = v8::String::new(scope, "__diting_onBroadcastOpen").unwrap();
    if let Some(hook) = global
        .get(scope, hook_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        v8::tc_scope!(let tc, scope);
        let _ = hook.call(tc, global.into(), &[this.into()]);
        if tc.has_caught() {
            tc.reset();
        }
    }
}

fn bc_fire(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    ch: Local<v8::Object>,
    data: Local<v8::Value>,
    origin: Option<Local<v8::Value>>,
) {
    let iwk = v8::String::new(scope, "_incWin").unwrap();
    let inc_win = ch
        .get(scope, iwk.into())
        .filter(|v| v.is_object() && !v.is_null() && !v.strict_equals(global.into()));
    let saved_inc =
        inc_win.map(|inc| super::iframe_nav_d1n::swap_incumbent_window(scope, global, inc));
    {
        v8::tc_scope!(let tc, scope);
        let mk = v8::String::new(tc, "MessageEvent").unwrap();
        let dk = v8::String::new(tc, "dispatchEvent").unwrap();
        if let (Some(mc), Some(df)) = (
            global
                .get(tc, mk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ch.get(tc, dk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        ) {
            let init = v8::Object::new(tc);
            if data.is_undefined() {
                let raw_k = v8::String::new(tc, "__rawUndefinedData").unwrap();
                let tv = v8::Boolean::new(tc, true);
                init.set(tc, raw_k.into(), tv.into());
            }
            let datak = v8::String::new(tc, "data").unwrap();
            init.set(tc, datak.into(), data);
            if let Some(ov) = origin.filter(|v| v.is_string()) {
                let ok = v8::String::new(tc, "origin").unwrap();
                init.set(tc, ok.into(), ov);
            }
            let mt = v8::String::new(tc, "message").unwrap();
            if let Some(ev) = mc.new_instance(tc, &[mt.into(), init.into()]) {
                if let Some(st) = crate::native::event::state_of(tc, ev) {
                    let tv = v8::Boolean::new(tc, true);
                    st.set_index(tc, crate::native::event::S_TRUSTED, tv.into());
                }
                let _ = df.call(tc, ch.into(), &[ev.into()]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    if let Some(saved) = saved_inc {
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, saved);
    }
}

pub(super) unsafe extern "C" fn cb_bc_fire(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let ok = v8::String::new(scope, "_origin").unwrap();
    let orig = args.this().get(scope, ok.into());
    bc_fire(scope, global, args.this(), args.get(0), orig);
}

pub(super) unsafe extern "C" fn cb_bc_deliver(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(ch) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ck = v8::String::new(scope, "_closed").unwrap();
    if ch
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let msg = pair
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let orig = pair.get_index(scope, 2);
    let global = scope.get_current_context().global(scope);
    bc_fire(scope, global, ch, msg, orig);
}

pub(super) unsafe extern "C" fn cb_bc_post_message(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "BroadcastChannel",
        "postMessage",
    ) {
        return;
    }
    let this = args.this();
    let ck = v8::String::new(scope, "_closed").unwrap();
    if this
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        throw_dom_exception(
            scope,
            "Failed to execute 'postMessage' on 'BroadcastChannel': the channel is closed.",
            "InvalidStateError",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let cl_k = v8::String::new(scope, "_closing").unwrap();
    if global
        .get(scope, cl_k.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let reg_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(reg) =
        read_patch_slot(scope, global, reg_slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let pkk = v8::String::new(scope, "_partKey").unwrap();
    let nk = v8::String::new(scope, "name").unwrap();
    let Some(bucket_v) = this
        .get(scope, pkk.into())
        .filter(|v| v.is_string())
        .or_else(|| this.get(scope, nk.into()))
    else {
        return;
    };
    let ok = v8::String::new(scope, "_origin").unwrap();
    let sender_orig = this
        .get(scope, ok.into())
        .unwrap_or_else(|| v8::String::new(scope, "").unwrap().into());
    let msg = args.get(0);
    let Some(first_clone) = super::clone_worker_d1h::structured_clone_value(scope, global, msg)
    else {
        return;
    };
    {
        let bucket_rust = bucket_v.to_rust_string_lossy(scope);
        let orig_rust = sender_orig.to_rust_string_lossy(scope);
        super::worker_port_bc_d1r::on_bc_post(scope, global, &bucket_rust, &orig_rust, first_clone);
    }
    let Some(set) = reg
        .get(scope, bucket_v)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let rmk = v8::String::new(scope, "_runAsMacrotask").unwrap();
    let Some(run_mt) = global
        .get(scope, rmk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let arr = set.as_array(scope);
    let mut used_first = false;
    for i in 0..arr.length() {
        let Some(ch) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if ch.strict_equals(this.into()) {
            continue;
        }
        if ch
            .get(scope, ck.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            continue;
        }
        let payload = if !used_first {
            used_first = true;
            first_clone
        } else {
            super::clone_worker_d1h::structured_clone_value(scope, global, first_clone)
                .unwrap_or(first_clone)
        };
        let triple = v8::Array::new(scope, 3);
        triple.set_index(scope, 0, ch.into());
        triple.set_index(scope, 1, payload);
        triple.set_index(scope, 2, sender_orig);
        if let Some(cb) = v8::Function::builder_raw(cb_bc_deliver)
            .data(triple.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let _ = run_mt.call(scope, global.into(), &[cb.into()]);
        }
    }
    let hook_k = v8::String::new(scope, "__diting_onBroadcastPost").unwrap();
    if let Some(hook) = global
        .get(scope, hook_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let name_v = this
            .get(scope, nk.into())
            .unwrap_or_else(|| v8::String::empty(scope).into());
        let cross_payload = if !used_first {
            first_clone
        } else {
            super::clone_worker_d1h::structured_clone_value(scope, global, first_clone)
                .unwrap_or(first_clone)
        };
        v8::tc_scope!(let tc, scope);
        let _ = hook.call(tc, global.into(), &[sender_orig, name_v, cross_payload]);
        if tc.has_caught() {
            tc.reset();
        }
    }
}

pub(super) unsafe extern "C" fn cb_bc_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let ck = v8::String::new(scope, "_closed").unwrap();
    if this
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    this.set(scope, ck.into(), tv.into());
    let global = scope.get_current_context().global(scope);
    let reg_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(reg) =
        read_patch_slot(scope, global, reg_slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let pkk = v8::String::new(scope, "_partKey").unwrap();
    let nk = v8::String::new(scope, "name").unwrap();
    let Some(bucket_v) = this
        .get(scope, pkk.into())
        .filter(|v| v.is_string())
        .or_else(|| this.get(scope, nk.into()))
    else {
        return;
    };
    let bucket_rust = bucket_v.to_rust_string_lossy(scope);
    super::worker_port_bc_d1r::on_bc_close(scope, &bucket_rust);
    if let Some(set) = reg
        .get(scope, bucket_v)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = set.delete(scope, this.into());
        if set.size() == 0 {
            let _ = reg.delete(scope, bucket_v);
        }
    }
    let hook_k = v8::String::new(scope, "__diting_onBroadcastClose").unwrap();
    if let Some(hook) = global
        .get(scope, hook_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        v8::tc_scope!(let tc, scope);
        let _ = hook.call(tc, global.into(), &[this.into()]);
        if tc.has_caught() {
            tc.reset();
        }
    }
}

pub(super) fn deliver_remote_broadcast_to_realm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    reg_slot: i32,
    bucket_key: &str,
    sender_origin: &str,
    first_val: Local<'s, v8::Value>,
) {
    let Some(reg) =
        read_patch_slot(scope, global, reg_slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let bucket_v = v8::String::new(scope, bucket_key).unwrap();
    let Some(set) = reg
        .get(scope, bucket_v.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let rmk = v8::String::new(scope, "_runAsMacrotask").unwrap();
    let run_mt = global
        .get(scope, rmk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let ck = v8::String::new(scope, "_closed").unwrap();
    let sender_orig_v: Local<v8::Value> = v8::String::new(scope, sender_origin).unwrap().into();
    let arr = set.as_array(scope);
    let mut used_first = false;
    for i in 0..arr.length() {
        let Some(ch) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if ch
            .get(scope, ck.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            continue;
        }
        let payload = if !used_first {
            used_first = true;
            first_val
        } else {
            super::clone_worker_d1h::structured_clone_value(scope, global, first_val)
                .unwrap_or(first_val)
        };
        if let Some(rm) = run_mt {
            let triple = v8::Array::new(scope, 3);
            triple.set_index(scope, 0, ch.into());
            triple.set_index(scope, 1, payload);
            triple.set_index(scope, 2, sender_orig_v);
            if let Some(cb) = v8::Function::builder_raw(cb_bc_deliver)
                .data(triple.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                let _ = rm.call(scope, global.into(), &[cb.into()]);
            }
        } else {
            bc_fire(scope, global, ch, payload, Some(sender_orig_v));
        }
    }
}

pub fn install_broadcastchannel(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let bk = v8::String::new(scope, "BroadcastChannel").unwrap();
    if global
        .get(scope, bk.into())
        .map(|v| !v.is_undefined())
        .unwrap_or(false)
    {
        return;
    }
    let reg = v8::Map::new(scope);
    let reg_slot = alloc_patch_slot(scope, global, reg.into());
    let rsmi = v8::Integer::new(scope, reg_slot);
    let Some(ctor) = make_ctor(scope, cb_bc_ctor, "BroadcastChannel", 1, Some(rsmi.into())) else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    if let Some(proto) = ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(f) = make_native_fn(
            scope,
            cb_bc_post_message,
            "postMessage",
            1,
            Some(rsmi.into()),
        ) {
            let k = v8::String::new(scope, "postMessage").unwrap();
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
            super::finalize_ladders::mark_self_arity(
                scope,
                f,
                "BroadcastChannel",
                "postMessage",
                1,
                false,
            );
        }
        if let Some(f) = make_native_fn(scope, cb_bc_fire, "_fire", 1, None) {
            let k = v8::String::new(scope, "_fire").unwrap();
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
        if let Some(f) = make_native_fn(scope, cb_bc_close, "close", 0, Some(rsmi.into())) {
            let k = v8::String::new(scope, "close").unwrap();
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }
    global.set(scope, bk.into(), ctor.into());
    call_acc_helper(scope, global, "__accRo", ctor, &["name"]);
    call_acc_helper(
        scope,
        global,
        "__acc",
        ctor,
        &["onmessage", "onmessageerror"],
    );
}
