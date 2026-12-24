//! Native `IDBRequest`, `IDBOpenDBRequest`, and `IDBTransaction`.

use crate::webidl::core::v8_helpers::rv_opt;
use v8::{Local, PropertyAttribute};

use super::idb_keys::{
    cb_idb_illegal_ctor, def_pub_method, idb_argc, idb_brand, idb_err, idb_get_obj, idb_set,
    idb_str_list, inherit_iface, install_idb_handlers, js_to_v8_string, mint_proto_obj,
    throw_idb_err, throw_idb_ex, WM_IX, WM_OS, WM_PARENTS, WM_RQ, WM_TX,
};
use super::idb_range::{
    enqueue_mt, enqueue_task, idb_err_event, idb_fire, idb_new_event, idb_schedule_deactivate,
    mint_idb_et,
};
use crate::webidl::core::v8_util::{
    as_arr, as_map, as_obj, idx_fn, idx_obj, prop_arr, prop_bool, prop_fn, prop_map, prop_obj,
    prop_set, prop_str_lossy, set_prop_bool, set_prop_i32, webidl_cb,
};
use crate::webidl::core::value_families::{build_iface, seal_iface};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, RawCb};
use crate::webidl::media::audio_nodes::def_acc_on;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_idb_queue_mt, cb_idb_internal_step_mt, cb_idb_complete_mt, cb_idb_abort_mt,
    cb_idb_snap_undo, cb_rq_result, cb_rq_error, cb_rq_source, cb_rq_tx, cb_rq_ready_state,
    cb_tx_store_names, cb_tx_mode, cb_tx_durability, cb_tx_db, cb_tx_error, cb_tx_abort,
    cb_tx_commit, cb_tx_object_store,
);

// ============================================================================
// Requests & Transactions
// ============================================================================

pub(crate) fn idb_new_req<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cls_name: &str,
    source: Local<'_, v8::Value>,
    tx_opt: Option<Local<'_, v8::Object>>,
) -> Option<Local<'s, v8::Object>> {
    let r = mint_idb_et(scope, global, cls_name)?;
    let rs = v8::Object::new(scope);
    let fls = v8::Boolean::new(scope, false);
    let undef = v8::undefined(scope);
    let nul = v8::null(scope);
    let src_v: Local<v8::Value> = if source.is_undefined() {
        nul.into()
    } else {
        source
    };
    let tx_v: Local<v8::Value> = match tx_opt {
        Some(t) => t.into(),
        None => nul.into(),
    };
    let h = v8::Object::with_prototype_and_properties(scope, nul.into(), &[], &[]);
    set_prop(scope, rs, "done", fls.into());
    set_prop(scope, rs, "result", undef.into());
    set_prop(scope, rs, "error", nul.into());
    set_prop(scope, rs, "source", src_v);
    set_prop(scope, rs, "tx", tx_v);
    set_prop(scope, rs, "h", h.into());
    idb_set(scope, WM_RQ, r, rs.into());
    if let Some(tx) = tx_opt {
        idb_set(scope, WM_PARENTS, r, tx.into());
    }
    Some(r)
}

webidl_cb!(fn cb_idb_queue_mt(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let req = idx_obj(scope, ctx, 0)?;
    let produce = idx_fn(scope, ctx, 1)?;
    let global = scope.get_current_context().global(scope);
    let rs = idb_get_obj(scope, WM_RQ, req.into())?;
    let tx_opt = get_prop(scope, rs, "tx")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj);
    let t_opt = tx_opt.and_then(|tx| idb_get_obj(scope, WM_TX, tx.into()));

    let aborted = t_opt.is_some_and(|t| prop_bool(scope, t, "aborted"));
    let mut err_opt: Option<Local<v8::Value>> = None;
    if aborted {
        err_opt = Some(idb_err(
            scope,
            global,
            "AbortError",
            "The transaction was aborted, so the request cannot be fulfilled.",
        ));
    } else {
        let undef = v8::undefined(scope);
        let res = {
            v8::tc_scope!(let tc, scope);
            match produce.call(tc, undef.into(), &[]) {
                Some(v) => Ok(v),
                None => {
                    let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                    tc.reset();
                    Err(ex)
                }
            }
        };
        match res {
            Ok(v) => set_prop(scope, rs, "result", v),
            Err(ex) => err_opt = Some(ex),
        }
    }
    set_prop_bool(scope, rs, "done", true);

    if let Some(err) = err_opt {
        let undef = v8::undefined(scope);
        set_prop(scope, rs, "error", err);
        set_prop(scope, rs, "result", undef.into());
        if let Some(ev) = idb_err_event(scope, global) {
            let listener_threw =
                super::idb_range::idb_fire_in_tx(scope, global, req, ev, tx_opt, t_opt);
            let prevented = prop_bool(scope, ev, "defaultPrevented");
            if !listener_threw {
                if let (Some(tx), Some(t)) = (tx_opt, t_opt) {
                    let still_open =
                        !prop_bool(scope, t, "aborted") && !prop_bool(scope, t, "done");
                    if !prevented && still_open {
                        idb_abort(scope, global, tx, Some(err));
                    }
                }
            }
        }
    } else if let Some(ev) = idb_new_event(scope, global, "success", false, false) {
        let _ = super::idb_range::idb_fire_in_tx(scope, global, req, ev, tx_opt, t_opt);
    }

    if let (Some(tx), Some(t)) = (tx_opt, t_opt) {
        if prop_bool(scope, rs, "done") {
            if let Some(live) = prop_set(scope, t, "live") {
                let _ = live.delete(scope, req.into());
            }
        }
        idb_maybe_complete(scope, global, tx);
    }
});

fn idb_tx_overlaps(
    scope: &mut v8::PinScope<'_, '_>,
    a: Local<'_, v8::Object>,
    b: Local<'_, v8::Object>,
) -> bool {
    let mode_a = prop_str_lossy(scope, a, "mode").unwrap_or_default();
    let mode_b = prop_str_lossy(scope, b, "mode").unwrap_or_default();
    if mode_a == "readonly" && mode_b == "readonly" {
        return false;
    }
    let Some(sa) = prop_set(scope, a, "scope") else {
        return false;
    };
    let Some(sb) = prop_set(scope, b, "scope") else {
        return false;
    };
    let arr = sa.as_array(scope);
    for i in 0..arr.length() {
        if let Some(k) = arr.get_index(scope, i) {
            if sb.has(scope, k).unwrap_or(false) {
                return true;
            }
        }
    }
    false
}

fn idb_tx_blocked(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    tx: Local<'_, v8::Object>,
    t: Local<'_, v8::Object>,
) -> bool {
    let Some(rec) = prop_obj(scope, t, "rec") else {
        return false;
    };
    let Some(q) = prop_arr(scope, rec, "activeTx") else {
        return false;
    };
    for i in 0..q.length() {
        let Some(other_tx) = idx_obj(scope, q, i) else {
            continue;
        };
        if other_tx.strict_equals(tx.into()) {
            break;
        }
        let Some(ot) = idb_get_obj(scope, WM_TX, other_tx.into()) else {
            continue;
        };
        let done = prop_bool(scope, ot, "done");
        if !done && idb_tx_overlaps(scope, ot, t) {
            return true;
        }
    }
    false
}

fn idb_tx_release(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    finished_tx: Local<'_, v8::Object>,
    t: Local<'_, v8::Object>,
) {
    let Some(rec) = prop_obj(scope, t, "rec") else {
        return;
    };
    let Some(q) = prop_arr(scope, rec, "activeTx") else {
        return;
    };
    let kept = v8::Array::new(scope, 0);
    let mut klen = 0u32;
    for i in 0..q.length() {
        if let Some(el) = q.get_index(scope, i) {
            if !el.strict_equals(finished_tx.into()) {
                kept.set_index(scope, klen, el);
                klen += 1;
            }
        }
    }
    set_prop(scope, rec, "activeTx", kept.into());
    for i in 0..kept.length() {
        let Some(tx2) = idx_obj(scope, kept, i) else {
            continue;
        };
        let Some(t2) = idb_get_obj(scope, WM_TX, tx2.into()) else {
            continue;
        };
        if idb_tx_blocked(scope, global, tx2, t2) {
            continue;
        }
        if let Some(wq) = prop_arr(scope, t2, "waitQ") {
            if wq.length() > 0 {
                let empty = v8::Array::new(scope, 0);
                set_prop(scope, t2, "waitQ", empty.into());
                for j in 0..wq.length() {
                    if let Some(ctx) = wq.get_index(scope, j) {
                        let is_internal = as_arr(ctx)
                            .and_then(|a| a.get_index(scope, 2))
                            .is_some_and(|v| v.boolean_value(scope));
                        if is_internal {
                            enqueue_task(scope, global, cb_idb_internal_step_mt, ctx);
                        } else {
                            enqueue_task(scope, global, cb_idb_queue_mt, ctx);
                        }
                    }
                }
            }
        }
        idb_maybe_complete(scope, global, tx2);
    }
}

webidl_cb!(fn cb_idb_internal_step_mt(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let tx = idx_obj(scope, ctx, 0)?;
    let step_fn = idx_fn(scope, ctx, 1)?;
    let token = ctx.get_index(scope, 3)?;
    let global = scope.get_current_context().global(scope);
    let t = idb_get_obj(scope, WM_TX, tx.into())?;
    if !prop_bool(scope, t, "aborted") && !prop_bool(scope, t, "done") {
        let undef = v8::undefined(scope);
        v8::tc_scope!(let tc, scope);
        let res = step_fn.call(tc, undef.into(), &[]);
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            idb_abort(tc, global, tx, ex);
        } else if let Some(err_v) = res.filter(|v| !v.is_null_or_undefined()) {
            idb_abort(tc, global, tx, Some(err_v));
        }
    }
    if let Some(live) = prop_set(scope, t, "live") {
        let _ = live.delete(scope, token);
    }
    idb_maybe_complete(scope, global, tx);
});

pub(crate) fn idb_queue_internal(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    tx: Local<'_, v8::Object>,
    step_fn: Local<'_, v8::Function>,
) {
    let token = v8::Object::new(scope);
    let ctx = v8::Array::new(scope, 4);
    ctx.set_index(scope, 0, tx.into());
    ctx.set_index(scope, 1, step_fn.into());
    ctx.set_index(scope, 2, v8::Boolean::new(scope, true).into());
    ctx.set_index(scope, 3, token.into());
    if let Some(t) = idb_get_obj(scope, WM_TX, tx.into()) {
        if let Some(live) = prop_set(scope, t, "live") {
            let _ = live.add(scope, token.into());
        }
        if idb_tx_blocked(scope, global, tx, t) {
            if let Some(wq) = prop_arr(scope, t, "waitQ") {
                wq.set_index(scope, wq.length(), ctx.into());
                return;
            }
        }
    }
    enqueue_task(scope, global, cb_idb_internal_step_mt, ctx.into());
}

pub(crate) fn idb_queue(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    req: Local<'_, v8::Object>,
    produce: Local<'_, v8::Function>,
) {
    let ctx = v8::Array::new(scope, 2);
    ctx.set_index(scope, 0, req.into());
    ctx.set_index(scope, 1, produce.into());
    if let Some(rs) = idb_get_obj(scope, WM_RQ, req.into()) {
        if let Some(tx) = get_prop(scope, rs, "tx")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(as_obj)
        {
            if let Some(t) = idb_get_obj(scope, WM_TX, tx.into()) {
                if let Some(live) = prop_set(scope, t, "live") {
                    let _ = live.add(scope, req.into());
                }
                if idb_tx_blocked(scope, global, tx, t) {
                    if let Some(wq) = prop_arr(scope, t, "waitQ") {
                        wq.set_index(scope, wq.length(), ctx.into());
                        return;
                    }
                }
            }
        }
    }
    enqueue_task(scope, global, cb_idb_queue_mt, ctx.into());
}

webidl_cb!(fn cb_idb_complete_mt(scope, args) -> Option<()> {
    let tx = as_obj(args.data())?;
    let global = scope.get_current_context().global(scope);
    let t = idb_get_obj(scope, WM_TX, tx.into())?;
    set_prop_bool(scope, t, "completeQueued", false);
    let done = prop_bool(scope, t, "done");
    let aborted = prop_bool(scope, t, "aborted");
    let live_sz = prop_set(scope, t, "live").map(|s| s.size()).unwrap_or(0);
    if done || aborted || live_sz > 0 {
        return None;
    }
    set_prop_bool(scope, t, "active", false);
    set_prop_bool(scope, t, "done", true);
    freeze_vc_tx_scope(scope, t);
    if get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "readwrite") {
        if let Some(rec) = prop_obj(scope, t, "rec") {
            super::idb_range::idb_persist_meta(scope, global, rec);
        }
    }
    if let Some(ev) = idb_new_event(scope, global, "complete", false, false) {
        idb_fire(scope, tx, ev);
    }
    if let Some(on_done) = prop_fn(scope, t, "onDone") {
        let how = v8_str(scope, "complete");
        let undef = v8::undefined(scope);
        let _ = on_done.call(scope, undef.into(), &[how.into()]);
    }
    idb_tx_release(scope, global, tx, t);
});

pub(crate) fn idb_maybe_complete(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    tx: Local<'_, v8::Object>,
) {
    let Some(t) = idb_get_obj(scope, WM_TX, tx.into()) else {
        return;
    };
    let done = prop_bool(scope, t, "done");
    let aborted = prop_bool(scope, t, "aborted");
    let cq = prop_bool(scope, t, "completeQueued");
    let live_sz = prop_set(scope, t, "live").map(|s| s.size()).unwrap_or(0);
    if done || aborted || live_sz > 0 || cq || idb_tx_blocked(scope, global, tx, t) {
        return;
    }
    set_prop_bool(scope, t, "completeQueued", true);
    // Schedule commit in a macrotask (setTimeout 0) so chained microtasks and
    // prior queued requests finish before transaction completion per W3C IDB §2.7.
    enqueue_task(scope, global, cb_idb_complete_mt, tx.into());
}

webidl_cb!(fn cb_idb_abort_mt(scope, args) -> Option<()> {
    let tx = as_obj(args.data())?;
    let global = scope.get_current_context().global(scope);
    let t = idb_get_obj(scope, WM_TX, tx.into())?;
    set_prop_bool(scope, t, "done", true);
    if let Some(ev) = idb_new_event(scope, global, "abort", true, false) {
        idb_fire(scope, tx, ev);
    }
    if let Some(on_done) = prop_fn(scope, t, "onDone") {
        let how = v8_str(scope, "abort");
        let undef = v8::undefined(scope);
        let _ = on_done.call(scope, undef.into(), &[how.into()]);
    }
    idb_tx_release(scope, global, tx, t);
});

pub(crate) fn idb_abort(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    tx: Local<'_, v8::Object>,
    error: Option<Local<'_, v8::Value>>,
) {
    let Some(t) = idb_get_obj(scope, WM_TX, tx.into()) else {
        return;
    };
    if prop_bool(scope, t, "done") || prop_bool(scope, t, "aborted") {
        return;
    }
    set_prop_bool(scope, t, "active", false);
    set_prop_bool(scope, t, "aborted", true);
    let err_v: Local<v8::Value> = error.unwrap_or_else(|| v8::null(scope).into());
    set_prop(scope, t, "error", err_v);

    if let Some(undo) = prop_arr(scope, t, "undo") {
        let len = undo.length();
        for i in (0..len).rev() {
            if let Some(uf) = idx_fn(scope, undo, i) {
                v8::tc_scope!(let tc, scope);
                let undef = v8::undefined(tc);
                let _ = uf.call(tc, undef.into(), &[]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
        }
        set_prop_i32(scope, undo.into(), "length", 0);
    }
    freeze_vc_tx_scope(scope, t);
    let scheduled_macro = v8::Function::builder_raw(cb_idb_abort_mt)
        .data(tx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
        .and_then(|f| {
            let st = prop_fn(scope, global, "setTimeout")?;
            let zero = v8::Integer::new(scope, 0);
            st.call(scope, global.into(), &[f.into(), zero.into()])
        })
        .is_some();
    if !scheduled_macro {
        enqueue_mt(scope, cb_idb_abort_mt, tx.into());
    }
}

fn freeze_vc_tx_scope(scope: &mut v8::PinScope<'_, '_>, t: Local<'_, v8::Object>) {
    if !get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "versionchange")
    {
        return;
    }
    if get_prop(scope, t, "finalScope").is_some_and(|v| v.is_array()) {
        return;
    }
    let out = v8::Array::new(scope, 0);
    if let Some(stores) = prop_obj(scope, t, "rec")
        .and_then(|r| get_prop(scope, r, "stores"))
        .and_then(as_map)
    {
        let arr = stores.as_array(scope);
        let mut i = 0u32;
        let mut idx = 0u32;
        while i < arr.length() {
            if let Some(k) = arr.get_index(scope, i) {
                out.set_index(scope, idx, k);
                idx += 1;
            }
            i += 2;
        }
    }
    set_prop(scope, t, "finalScope", out.into());
}

webidl_cb!(fn cb_idb_snap_undo(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let global = scope.get_current_context().global(scope);
    if let Some(tag) = ctx
        .get_index(scope, 0)
        .filter(|v| v.is_int32())
        .and_then(|v| v.int32_value(scope))
    {
        match tag {
            1 => {
                // Undo store creation: [1, os_bag]
                if let Some(os) = idx_obj(scope, ctx, 1) {
                    set_prop_bool(scope, os, "deleted", true);
                    mark_os_indexes_deleted(scope, global, os, true, false);
                }
            }
            2 => {
                // Undo store deletion: [2, os_bag]
                if let Some(os) = idx_obj(scope, ctx, 1) {
                    if !prop_bool(scope, os, "createdInTx") {
                        set_prop_bool(scope, os, "deleted", false);
                        mark_os_indexes_deleted(scope, global, os, false, true);
                    }
                }
            }
            3 => {
                // Undo store rename: [3, os_bag, srec, old_name]
                if let (Some(os), Some(srec), Some(old_n)) = (
                    idx_obj(scope, ctx, 1),
                    idx_obj(scope, ctx, 2),
                    ctx.get_index(scope, 3),
                ) {
                    if !prop_bool(scope, os, "createdInTx") {
                        set_prop(scope, srec, "name", old_n);
                        set_prop(scope, os, "name", old_n);
                    }
                }
            }
            4 => {
                // Undo index rename: [4, ix_bag, irec, old_name]
                if let (Some(ix), Some(irec), Some(old_n)) = (
                    idx_obj(scope, ctx, 1),
                    idx_obj(scope, ctx, 2),
                    ctx.get_index(scope, 3),
                ) {
                    if !prop_bool(scope, ix, "createdInTx") {
                        set_prop(scope, irec, "name", old_n);
                        set_prop(scope, ix, "name", old_n);
                    }
                }
            }
            _ => {}
        }
        return None;
    }
    let (Some(srec), Some(d), Some(sq)) = (
        idx_obj(scope, ctx, 0),
        ctx.get_index(scope, 1),
        ctx.get_index(scope, 2),
    ) else {
        return None;
    };
    set_prop(scope, srec, "data", d);
    set_prop(scope, srec, "seq", sq);
});

pub(crate) fn mark_os_indexes_deleted(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    os: Local<'_, v8::Object>,
    deleted: bool,
    skip_created_in_tx: bool,
) {
    let Some(ixs) = prop_map(scope, os, "ixs") else {
        return;
    };
    let arr = ixs.as_array(scope);
    let mut i = 1u32;
    while i < arr.length() {
        if let Some(ix_bag) = arr
            .get_index(scope, i)
            .and_then(|inst| idb_get_obj(scope, WM_IX, inst))
        {
            if !skip_created_in_tx || !prop_bool(scope, ix_bag, "createdInTx") {
                set_prop_bool(scope, ix_bag, "deleted", deleted);
            }
        }
        i += 2;
    }
}

pub(crate) fn push_meta_undo(
    scope: &mut v8::PinScope<'_, '_>,
    t: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) {
    if let (Some(undo), Some(uf)) = (
        prop_arr(scope, t, "undo"),
        v8::Function::builder_raw(cb_idb_snap_undo)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) {
        undo.set_index(scope, undo.length(), uf.into());
    }
}

fn clone_kp_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    kp: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(arr) = as_arr(kp) {
        let len = arr.length();
        let out = v8::Array::new(scope, len as i32);
        for i in 0..len {
            if let Some(el) = arr.get_index(scope, i) {
                out.set_index(scope, i, el);
            }
        }
        out.into()
    } else {
        kp
    }
}

pub(crate) fn idb_snap(
    scope: &mut v8::PinScope<'_, '_>,
    t: Local<'_, v8::Object>,
    srec: Local<'_, v8::Object>,
) {
    let Some(snapped) = prop_set(scope, t, "snapped") else {
        return;
    };
    if snapped.has(scope, srec.into()).unwrap_or(false) {
        return;
    }
    let _ = snapped.add(scope, srec.into());
    let d_copy = v8::Map::new(scope);
    if let Some(orig) = prop_map(scope, srec, "data") {
        let arr = orig.as_array(scope);
        let mut i = 0;
        while i + 1 < arr.length() {
            if let (Some(k), Some(v)) = (arr.get_index(scope, i), arr.get_index(scope, i + 1)) {
                let _ = d_copy.set(scope, k, v);
            }
            i += 2;
        }
    }
    let sq = get_prop(scope, srec, "seq").unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let ctx = v8::Array::new(scope, 3);
    ctx.set_index(scope, 0, srec.into());
    ctx.set_index(scope, 1, d_copy.into());
    ctx.set_index(scope, 2, sq);
    if let (Some(undo), Some(uf)) = (
        prop_arr(scope, t, "undo"),
        v8::Function::builder_raw(cb_idb_snap_undo)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) {
        undo.set_index(scope, undo.length(), uf.into());
    }
}

pub(crate) fn idb_new_tx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Object>,
    db: Local<'_, v8::Object>,
    names: &[Local<'_, v8::String>],
    mode: &str,
    durability: &str,
) -> Option<Local<'s, v8::Object>> {
    let tx = mint_idb_et(scope, global, "IDBTransaction")?;
    let t = v8::Object::new(scope);
    let sc = v8::Set::new(scope);
    for &nv in names {
        let _ = sc.add(scope, nv.into());
    }
    let live = v8::Set::new(scope);
    let fls = v8::Boolean::new(scope, false);
    let nul = v8::null(scope);
    let undo = v8::Array::new(scope, 0);
    let snapped = v8::Set::new(scope);
    let stores = v8::Map::new(scope);
    let h = v8::Object::with_prototype_and_properties(scope, nul.into(), &[], &[]);
    let mv = v8_str(scope, mode);
    let dv = v8_str(scope, durability);

    set_prop(scope, t, "rec", rec.into());
    set_prop(scope, t, "db", db.into());
    set_prop(scope, t, "mode", mv.into());
    set_prop(scope, t, "durability", dv.into());
    set_prop(scope, t, "scope", sc.into());
    set_prop(scope, t, "live", live.into());
    set_prop(scope, t, "done", fls.into());
    set_prop(scope, t, "aborted", fls.into());
    set_prop(scope, t, "committing", fls.into());
    set_prop_bool(scope, t, "active", true);
    set_prop_i32(scope, t, "dispatchDepth", 0);
    set_prop(scope, t, "completeQueued", fls.into());
    set_prop(scope, t, "error", nul.into());
    set_prop(scope, t, "undo", undo.into());
    set_prop(scope, t, "snapped", snapped.into());
    set_prop(scope, t, "stores", stores.into());
    let wait_q = v8::Array::new(scope, 0);
    set_prop(scope, t, "waitQ", wait_q.into());
    set_prop(scope, t, "onDone", nul.into());
    set_prop(scope, t, "h", h.into());

    idb_set(scope, WM_TX, tx, t.into());
    idb_set(scope, WM_PARENTS, tx, db.into());
    let active_tx = prop_arr(scope, rec, "activeTx");
    let active_tx = match active_tx {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            set_prop(scope, rec, "activeTx", a.into());
            a
        }
    };
    active_tx.set_index(scope, active_tx.length(), tx.into());
    idb_schedule_deactivate(scope, global, t);
    idb_maybe_complete(scope, global, tx);
    Some(tx)
}

pub(crate) fn idb_store_inst<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    tx: Local<'_, v8::Object>,
    srec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let t = idb_get_obj(scope, WM_TX, tx.into())?;
    let stores = prop_map(scope, t, "stores")?;
    if let Some(existing) = stores
        .get(scope, srec.into())
        .filter(|v| !v.is_undefined())
        .and_then(as_obj)
    {
        return Some(existing);
    }
    let s = mint_proto_obj(scope, global, "IDBObjectStore")?;
    let os = v8::Object::new(scope);
    let ixs = v8::Map::new(scope);
    let fls = v8::Boolean::new(scope, false);
    set_prop(scope, os, "tx", tx.into());
    set_prop(scope, os, "srec", srec.into());
    if let Some(nm) = get_prop(scope, srec, "name") {
        set_prop(scope, os, "name", nm);
    }
    if let Some(kp) = get_prop(scope, srec, "keyPath") {
        let ckp = clone_kp_val(scope, kp);
        set_prop(scope, os, "keyPath", ckp);
    }
    set_prop(scope, os, "ixs", ixs.into());
    set_prop(scope, os, "deleted", fls.into());
    set_prop(scope, os, "createdInTx", fls.into());
    idb_set(scope, WM_OS, s, os.into());
    let _ = stores.set(scope, srec.into(), s.into());
    Some(s)
}

pub(crate) fn idb_index_inst<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    store: Local<'_, v8::Object>,
    irec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let os = idb_get_obj(scope, WM_OS, store.into())?;
    let ixs = prop_map(scope, os, "ixs")?;
    if let Some(existing) = ixs
        .get(scope, irec.into())
        .filter(|v| !v.is_undefined())
        .and_then(as_obj)
    {
        return Some(existing);
    }
    let x = mint_proto_obj(scope, global, "IDBIndex")?;
    let ix = v8::Object::new(scope);
    let fls = v8::Boolean::new(scope, false);
    set_prop(scope, ix, "store", store.into());
    set_prop(scope, ix, "irec", irec.into());
    if let Some(nm) = get_prop(scope, irec, "name") {
        set_prop(scope, ix, "name", nm);
    }
    if let Some(kp) = get_prop(scope, irec, "keyPath") {
        let ckp = clone_kp_val(scope, kp);
        set_prop(scope, ix, "keyPath", ckp);
    }
    set_prop(scope, ix, "deleted", fls.into());
    set_prop(scope, ix, "createdInTx", fls.into());
    idb_set(scope, WM_IX, x, ix.into());
    let _ = ixs.set(scope, irec.into(), x.into());
    Some(x)
}

// ============================================================================
// IDBRequest & IDBTransaction prototype callbacks
// ============================================================================

webidl_cb!(fn cb_rq_result(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_RQ, args.this().into())?;
    if !prop_bool(scope, s, "done") {
        throw_idb_err(
            scope,
            global,
            "InvalidStateError",
            "Failed to read the 'result' property from 'IDBRequest': The request has not finished.",
        );
        return None;
    }
    rv_opt(&mut rv, get_prop(scope, s, "result"));
});

webidl_cb!(fn cb_rq_error(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_RQ, args.this().into())?;
    if !prop_bool(scope, s, "done") {
        throw_idb_err(
            scope,
            global,
            "InvalidStateError",
            "Failed to read the 'error' property from 'IDBRequest': The request has not finished.",
        );
        return None;
    }
    rv_opt(&mut rv, get_prop(scope, s, "error"));
});

webidl_cb!(fn cb_rq_source(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_RQ, args.this().into())?;
    rv_opt(&mut rv, get_prop(scope, s, "source"));
});

webidl_cb!(fn cb_rq_tx(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_RQ, args.this().into())?;
    rv_opt(&mut rv, get_prop(scope, s, "tx"));
});

webidl_cb!(fn cb_rq_ready_state(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_RQ, args.this().into())?;
    let done = prop_bool(scope, s, "done");
    rv.set(v8_str(scope, if done { "done" } else { "pending" }).into());
});

webidl_cb!(fn cb_tx_store_names(scope, global, args, mut rv) {
    if idb_brand(scope, global, WM_TX, args.this().into()).is_none() {
        return;
    }
    rv_opt(&mut rv, idb_str_list(scope, global, 0, args.this().into()));
});

webidl_cb!(fn cb_tx_mode(scope, global, args, mut rv) -> Option<()> {
    let t = idb_brand(scope, global, WM_TX, args.this().into())?;
    rv_opt(&mut rv, get_prop(scope, t, "mode"));
});

webidl_cb!(fn cb_tx_durability(scope, global, args, mut rv) -> Option<()> {
    let t = idb_brand(scope, global, WM_TX, args.this().into())?;
    rv_opt(&mut rv, get_prop(scope, t, "durability"));
});

webidl_cb!(fn cb_tx_db(scope, global, args, mut rv) -> Option<()> {
    let t = idb_brand(scope, global, WM_TX, args.this().into())?;
    rv_opt(&mut rv, get_prop(scope, t, "db"));
});

webidl_cb!(fn cb_tx_error(scope, global, args, mut rv) -> Option<()> {
    let t = idb_brand(scope, global, WM_TX, args.this().into())?;
    rv_opt(&mut rv, get_prop(scope, t, "error"));
});

webidl_cb!(fn cb_tx_abort(scope, global, args) -> Option<()> {
    let t = idb_brand(scope, global, WM_TX, args.this().into())?;
    if prop_bool(scope, t, "done")
        || prop_bool(scope, t, "aborted")
        || prop_bool(scope, t, "committing")
    {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "abort",
            "IDBTransaction",
            "The transaction has finished.",
        );
        return None;
    }
    idb_abort(scope, global, args.this(), None);
});

webidl_cb!(fn cb_tx_commit(scope, global, args) -> Option<()> {
    let t = idb_brand(scope, global, WM_TX, args.this().into())?;
    if prop_bool(scope, t, "done")
        || prop_bool(scope, t, "aborted")
        || prop_bool(scope, t, "committing")
        || !prop_bool(scope, t, "active")
    {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "commit",
            "IDBTransaction",
            "The transaction is not active.",
        );
        return None;
    }
    set_prop_bool(scope, t, "active", false);
    set_prop_bool(scope, t, "committing", true);
    idb_maybe_complete(scope, global, args.this());
});

webidl_cb!(fn cb_tx_object_store(scope, global, args, mut rv) -> Option<()> {
    let t = idb_brand(scope, global, WM_TX, args.this().into())?;
    if !idb_argc(scope, args.length(), 1, "objectStore", "IDBTransaction") {
        return None;
    }
    if prop_bool(scope, t, "done") || prop_bool(scope, t, "aborted") {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "objectStore",
            "IDBTransaction",
            "The transaction has finished.",
        );
        return None;
    }
    let nv = js_to_v8_string(scope, args.get(0))?;
    let srec_opt = prop_obj(scope, t, "rec")
        .and_then(|r| get_prop(scope, r, "stores"))
        .and_then(as_map)
        .and_then(|m| m.get(scope, nv.into()))
        .filter(|v| !v.is_undefined())
        .and_then(as_obj);
    let is_vc = get_prop(scope, t, "mode")
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "versionchange");
    let in_scope = is_vc
        || prop_set(scope, t, "scope").is_some_and(|s| s.has(scope, nv.into()).unwrap_or(false));
    let Some(srec) = srec_opt.filter(|_| in_scope) else {
        throw_idb_ex(
            scope,
            global,
            "NotFoundError",
            "objectStore",
            "IDBTransaction",
            "The specified object store was not found.",
        );
        return None;
    };
    rv_opt(&mut rv, idb_store_inst(scope, global, args.this(), srec));
});

pub(crate) fn install_idb_tx(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let et_ctor = prop_obj(scope, global, "EventTarget");

    // IDBRequest & IDBOpenDBRequest
    if let Some((rq_ctor, rq_p)) =
        build_iface(scope, global, "IDBRequest", 0, cb_idb_illegal_ctor, None)
    {
        inherit_iface(scope, rq_ctor, rq_p, et_ctor);
        for (prop, cb) in [
            ("result", cb_rq_result as RawCb),
            ("error", cb_rq_error as RawCb),
            ("source", cb_rq_source as RawCb),
            ("transaction", cb_rq_tx as RawCb),
            ("readyState", cb_rq_ready_state as RawCb),
        ] {
            let gname = format!("get {prop}");
            if let Some(gf) = make_native_fn(scope, cb, &gname, 0, None) {
                def_acc_on(scope, global, rq_p, prop, gf, None);
            }
        }
        install_idb_handlers(scope, global, rq_p, WM_RQ, &["success", "error"]);
        let sym = v8::Symbol::get_to_string_tag(scope);
        let tv = v8_str(scope, "IDBRequest");
        let _ = rq_p.define_own_property(
            scope,
            sym.into(),
            tv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        seal_iface(scope, rq_ctor, rq_p);

        if let Some((open_ctor, open_p)) = build_iface(
            scope,
            global,
            "IDBOpenDBRequest",
            0,
            cb_idb_illegal_ctor,
            None,
        ) {
            inherit_iface(scope, open_ctor, open_p, Some(rq_ctor));
            install_idb_handlers(scope, global, open_p, WM_RQ, &["blocked", "upgradeneeded"]);
            let tv2 = v8_str(scope, "IDBOpenDBRequest");
            let _ = open_p.define_own_property(
                scope,
                sym.into(),
                tv2.into(),
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
            );
            seal_iface(scope, open_ctor, open_p);
        }
    }

    // IDBTransaction
    if let Some((tx_ctor, tx_p)) = build_iface(
        scope,
        global,
        "IDBTransaction",
        0,
        cb_idb_illegal_ctor,
        None,
    ) {
        inherit_iface(scope, tx_ctor, tx_p, et_ctor);
        for (prop, cb) in [
            ("objectStoreNames", cb_tx_store_names as RawCb),
            ("mode", cb_tx_mode as RawCb),
            ("durability", cb_tx_durability as RawCb),
            ("db", cb_tx_db as RawCb),
            ("error", cb_tx_error as RawCb),
        ] {
            let gname = format!("get {prop}");
            if let Some(gf) = make_native_fn(scope, cb, &gname, 0, None) {
                def_acc_on(scope, global, tx_p, prop, gf, None);
            }
        }
        install_idb_handlers(scope, global, tx_p, WM_TX, &["abort", "complete", "error"]);
        def_pub_method(scope, tx_p, "abort", 0, cb_tx_abort, None);
        def_pub_method(scope, tx_p, "commit", 0, cb_tx_commit, None);
        def_pub_method(scope, tx_p, "objectStore", 1, cb_tx_object_store, None);
        let sym = v8::Symbol::get_to_string_tag(scope);
        let tv = v8_str(scope, "IDBTransaction");
        let _ = tx_p.define_own_property(
            scope,
            sym.into(),
            tv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        seal_iface(scope, tx_ctor, tx_p);
    }
}
