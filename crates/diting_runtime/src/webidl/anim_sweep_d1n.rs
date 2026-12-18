//! Sliced CSS animation sweep, beheading heal, overflow drain, microtask
//! drain, and subtree schedule/cancel entrypoints split out of
//! `anim_lifecycle_d1n.rs`.

use super::anim_lifecycle_d1n::{
    animation_check_in, cancel_animations_in_subtree, date_now, dispatch_animation_event,
    read_state, st_arr, st_bool, st_i32, st_map, st_obj, st_set, st_set_bool, st_set_i32,
    ANIM_SWEEP_SLICE_MS, ST_ANIM_CAPPED_TAIL, ST_ANIM_CHECK_QUEUED, ST_ANIM_CSSOM_GEN,
    ST_ANIM_DEFERRED, ST_ANIM_DRAINING_DEFERRED, ST_ANIM_EPOCH_BUDGET, ST_ANIM_INSERT_GEN,
    ST_ANIM_INSERT_STAMP, ST_ANIM_OVERFLOW_QUEUED, ST_ANIM_PENDING, ST_ANIM_SCAN_DEPTH,
    ST_ANIM_SWEEP_CONT_ARMED, ST_ANIM_SWEEP_IDX, ST_ANIM_SWEEP_WORK, ST_ANIM_TRACKED, ST_ANIM_WALK,
    ST_ANIM_WALK_IDX, ST_DRAIN_SWEEP_FN, ST_MICROTASK_DRAIN_FN, ST_TRANS_PENDING, ST_TRANS_TRACKED,
};
use super::anim_transition_d1n::{
    anim_candidate_selector, animation_css_gate, cancel_transitions_in_subtree,
    doc_has_inline_style, transition_check_one,
};
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop};
use super::finalize_window::{new_weak_map, wm_set};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local};

fn maybe_arm_sweep_cont(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
) {
    if st_bool(scope, state, ST_ANIM_SWEEP_CONT_ARMED) {
        return;
    }
    let idx = st_i32(scope, state, ST_ANIM_SWEEP_IDX).max(0) as u32;
    let wlen = st_arr(scope, state, ST_ANIM_SWEEP_WORK)
        .map(|a| a.length())
        .unwrap_or(0);
    if idx >= wlen {
        return;
    }
    st_set_bool(scope, state, ST_ANIM_SWEEP_CONT_ARMED, true);
    if let Some(dfn) = state.get_index(scope, ST_DRAIN_SWEEP_FN) {
        let d4 = v8::Integer::new(scope, 4);
        let _ = call_global(scope, global, "setTimeout", &[dfn, d4.into()]);
    }
}

fn reset_anim_work_when_impossible(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    work: Local<'_, v8::Array>,
) {
    if let Some(tracked) = st_map(scope, state, ST_ANIM_TRACKED) {
        if tracked.size() > 0 {
            if let Some(de) = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "documentElement"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                cancel_animations_in_subtree(scope, global, state, de, None);
            }
            if let Some(fresh_wm) = new_weak_map(scope, global) {
                state.set_index(
                    scope,
                    super::anim_lifecycle_d1n::ST_ANIM_STARTED,
                    fresh_wm.into(),
                );
            }
        }
    }
    let zero = v8::Integer::new(scope, 0);
    set_prop(scope, work.into(), "length", zero.into());
    st_set_i32(scope, state, ST_ANIM_SWEEP_IDX, 0);
}

fn drain_sweep_slice(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
) {
    st_set_bool(scope, state, ST_ANIM_SWEEP_CONT_ARMED, false);
    let Some(work) = st_arr(scope, state, ST_ANIM_SWEEP_WORK) else {
        return;
    };
    let start_idx = st_i32(scope, state, ST_ANIM_SWEEP_IDX).max(0) as u32;
    if start_idx >= work.length() {
        if work.length() > 0 {
            let zero = v8::Integer::new(scope, 0);
            set_prop(scope, work.into(), "length", zero.into());
            st_set_i32(scope, state, ST_ANIM_SWEEP_IDX, 0);
        }
        return;
    }
    // Check once per batch whether CSS animations can exist anywhere in the
    // document before touching thousands of inserted elements.
    if !animation_css_gate(scope, global, state)
        || (!doc_has_inline_style(scope, global)
            && anim_candidate_selector(scope, global, state, false).as_deref() == Some(""))
    {
        reset_anim_work_when_impossible(scope, global, state, work);
        return;
    }
    maybe_arm_sweep_cont(scope, global, state);
    let t0 = date_now(scope, global);
    let mut processed: u32 = 0;
    loop {
        let idx = st_i32(scope, state, ST_ANIM_SWEEP_IDX).max(0) as u32;
        if idx >= work.length() {
            break;
        }
        st_set_i32(scope, state, ST_ANIM_SWEEP_IDX, (idx + 1) as i32);
        if let Some(w) = work
            .get_index(scope, idx)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(solo) =
                get_prop(scope, w, "_animSolo").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                animation_check_in(scope, global, state, solo, true);
            } else {
                animation_check_in(scope, global, state, w, false);
            }
        }
        processed += 1;
        let next_idx = st_i32(scope, state, ST_ANIM_SWEEP_IDX).max(0) as u32;
        if next_idx < work.length()
            && (processed & 15) == 0
            && date_now(scope, global) - t0 > ANIM_SWEEP_SLICE_MS
        {
            break;
        }
    }
    let cur_idx = st_i32(scope, state, ST_ANIM_SWEEP_IDX).max(0) as u32;
    if cur_idx >= work.length() {
        let zero = v8::Integer::new(scope, 0);
        set_prop(scope, work.into(), "length", zero.into());
        st_set_i32(scope, state, ST_ANIM_SWEEP_IDX, 0);
    }
}

pub(super) unsafe extern "C" fn cb_cssom_bump(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    let g = st_i32(scope, state, ST_ANIM_CSSOM_GEN);
    st_set_i32(scope, state, ST_ANIM_CSSOM_GEN, g + 1);
}

pub(super) unsafe extern "C" fn cb_dispatch_anim_event(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let ev_type = args.get(1).to_rust_string_lossy(scope);
    let name = args.get(2).to_rust_string_lossy(scope);
    let elapsed = args.get(3).number_value(scope).unwrap_or(0.0);
    let global = scope.get_current_context().global(scope);
    dispatch_animation_event(scope, global, el, &ev_type, &name, elapsed);
}

pub(super) unsafe extern "C" fn cb_anim_heal(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    st_set_i32(scope, state, ST_ANIM_SCAN_DEPTH, 0);
    st_set_bool(scope, state, ST_ANIM_DRAINING_DEFERRED, false);
    if let Some(work) = st_arr(scope, state, ST_ANIM_SWEEP_WORK) {
        let mut wlen = work.length();
        if let Some(walk) = st_arr(scope, state, ST_ANIM_WALK) {
            let start = st_i32(scope, state, ST_ANIM_WALK_IDX).max(0) as u32;
            for i in start..walk.length() {
                if let Some(el) = walk.get_index(scope, i) {
                    let box_obj = v8::Object::new(scope);
                    set_prop(scope, box_obj, "_animSolo", el);
                    work.set_index(scope, wlen, box_obj.into());
                    wlen += 1;
                }
            }
            let null_v: Local<v8::Value> = v8::null(scope).into();
            state.set_index(scope, ST_ANIM_WALK, null_v);
        }
        if let Some(def) = st_set(scope, state, ST_ANIM_DEFERRED) {
            if def.size() > 0 {
                let arr = def.as_array(scope);
                for i in 0..arr.length() {
                    if let Some(e) = arr.get_index(scope, i) {
                        work.set_index(scope, wlen, e);
                        wlen += 1;
                    }
                }
                def.clear();
            }
        }
    }
    st_set_bool(scope, state, ST_ANIM_SWEEP_CONT_ARMED, false);
    maybe_arm_sweep_cont(scope, global, state);
}

pub(super) unsafe extern "C" fn cb_drain_sweep_slice(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    drain_sweep_slice(scope, global, state);
}

pub(super) unsafe extern "C" fn cb_anim_overflow(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    st_set_bool(scope, state, ST_ANIM_OVERFLOW_QUEUED, false);
    st_set_i32(scope, state, ST_ANIM_EPOCH_BUDGET, 0);
    if let (Some(tail), Some(work)) = (
        st_set(scope, state, ST_ANIM_CAPPED_TAIL),
        st_arr(scope, state, ST_ANIM_SWEEP_WORK),
    ) {
        let arr = tail.as_array(scope);
        let mut wlen = work.length();
        for i in 0..arr.length() {
            if let Some(e) = arr.get_index(scope, i) {
                work.set_index(scope, wlen, e);
                wlen += 1;
            }
        }
        tail.clear();
    }
    drain_sweep_slice(scope, global, state);
}

pub(super) unsafe extern "C" fn cb_anim_microtask_drain(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    st_set_bool(scope, state, ST_ANIM_CHECK_QUEUED, false);
    if let (Some(pending), Some(work)) = (
        st_set(scope, state, ST_ANIM_PENDING),
        st_arr(scope, state, ST_ANIM_SWEEP_WORK),
    ) {
        if pending.size() > 0 {
            let arr = pending.as_array(scope);
            let mut wlen = work.length();
            for i in 0..arr.length() {
                if let Some(r) = arr.get_index(scope, i) {
                    work.set_index(scope, wlen, r);
                    wlen += 1;
                }
            }
            pending.clear();
        }
    }
    drain_sweep_slice(scope, global, state);
    if let Some(tp) = st_set(scope, state, ST_TRANS_PENDING) {
        if tp.size() > 0 {
            let no_tracked = st_map(scope, state, ST_TRANS_TRACKED).is_none_or(|m| m.size() == 0);
            let trans_impossible = no_tracked
                && (!animation_css_gate(scope, global, state)
                    || (!doc_has_inline_style(scope, global)
                        && anim_candidate_selector(scope, global, state, true).as_deref()
                            == Some("")));
            if trans_impossible {
                tp.clear();
            } else {
                let tb = tp.as_array(scope);
                tp.clear();
                for i in 0..tb.length() {
                    if let Some(el) = tb
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        v8::tc_scope!(let tc, scope);
                        transition_check_one(tc, global, state, el);
                    }
                }
            }
        }
    }
}

fn schedule_anim_with_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    root: Local<'_, v8::Object>,
    inserted: bool,
    is_elem_known: bool,
) {
    if !is_elem_known
        && !super::domcore_node_d2::is_element_proto_fast(scope, global, root)
        && get_prop(scope, root, "nodeType").and_then(|v| v.int32_value(scope)) != Some(1)
    {
        return;
    }
    if inserted {
        let g = st_i32(scope, state, ST_ANIM_INSERT_GEN) + 1;
        st_set_i32(scope, state, ST_ANIM_INSERT_GEN, g);
        let gv = v8::Integer::new(scope, g);
        if !root.is_proxy() {
            let pk = v8::String::new_from_one_byte(
                scope,
                b"diting:ains",
                v8::NewStringType::Internalized,
            )
            .unwrap();
            let priv_k = v8::Private::for_api(scope, Some(pk));
            let _ = root.set_private(scope, priv_k, gv.into());
        } else if let Some(wm) = st_obj(scope, state, ST_ANIM_INSERT_STAMP) {
            wm_set(scope, wm, root.into(), gv.into());
        }
    }
    if let Some(pending) = st_set(scope, state, ST_ANIM_PENDING) {
        let _ = pending.add(scope, root.into());
    }
    if st_bool(scope, state, ST_ANIM_CHECK_QUEUED) {
        return;
    }
    st_set_bool(scope, state, ST_ANIM_CHECK_QUEUED, true);
    if let (Some(p_ctor), Some(mfn)) = (
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        state.get_index(scope, ST_MICROTASK_DRAIN_FN),
    ) {
        if let Some(p) = call_method(scope, p_ctor, "resolve", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, p, "then", &[mfn]);
        }
    }
}

pub(crate) fn schedule_anim_insert_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state_opt: Option<Local<'_, v8::Array>>,
    root_v: Local<'_, v8::Value>,
    is_elem_known: bool,
) {
    let Ok(root) = Local::<v8::Object>::try_from(root_v) else {
        return;
    };
    if let Some(state) = state_opt {
        schedule_anim_with_state(scope, global, state, root, true, is_elem_known);
    } else {
        let tv = v8::Boolean::new(scope, true);
        let _ = call_global(
            scope,
            global,
            "_scheduleAnimationCheck",
            &[root_v, tv.into()],
        );
    }
}

pub(crate) fn cancel_anims_and_transitions_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state_opt: Option<Local<'_, v8::Array>>,
    root_v: Local<'_, v8::Value>,
    scan: Option<Local<'_, v8::Object>>,
    bits: i32,
    is_elem_known: bool,
) {
    let Some(state) = state_opt else {
        let nv: Local<v8::Value> = v8::null(scope).into();
        let _ = call_global(scope, global, "_cancelAnimationsInSubtree", &[root_v, nv]);
        let _ = call_global(scope, global, "_cancelTransitionsInSubtree", &[root_v, nv]);
        return;
    };
    let anim_active = st_map(scope, state, ST_ANIM_TRACKED).is_some_and(|m| m.size() > 0);
    let trans_active = st_map(scope, state, ST_TRANS_TRACKED).is_some_and(|m| m.size() > 0);
    if !anim_active && !trans_active {
        return;
    }
    let Ok(root) = Local::<v8::Object>::try_from(root_v) else {
        return;
    };
    let scan_set = if (bits & 0x400) != 0 {
        scan.and_then(|sc| {
            let ek = v8::String::new_from_one_byte(scope, b"e", v8::NewStringType::Internalized)
                .unwrap();
            let e_arr = sc
                .get(scope, ek.into())
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
            if e_arr.length() <= 1 {
                return None;
            }
            let set = v8::Set::new(scope);
            for i in 0..e_arr.length() {
                if let Some(ev) = e_arr.get_index(scope, i) {
                    let _ = set.add(scope, ev);
                }
            }
            Local::<v8::Object>::try_from(Local::<v8::Value>::from(set)).ok()
        })
    } else {
        None
    };
    if anim_active {
        cancel_animations_in_subtree(scope, global, state, root, scan_set);
    }
    if trans_active {
        cancel_transitions_in_subtree(scope, global, state, root, scan_set, is_elem_known);
    }
}

pub(super) unsafe extern "C" fn cb_schedule_anim(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(root) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    let inserted = args.get(1).boolean_value(scope);
    schedule_anim_with_state(scope, global, state, root, inserted, false);
}

pub(super) unsafe extern "C" fn cb_cancel_anims(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(root) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let scan_set = Local::<v8::Object>::try_from(args.get(1)).ok();
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    cancel_animations_in_subtree(scope, global, state, root, scan_set);
}
