//! Phase D1p: Native `IDBRequest`, `IDBOpenDBRequest`, and `IDBTransaction`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::idb_keys_d1p::{
    cb_idb_illegal_ctor, def_pub_method, idb_argc, idb_brand, idb_err, idb_str_list, idb_wm,
    inherit_iface, install_idb_handlers, js_to_v8_string, mint_proto_obj, throw_idb_err,
    throw_idb_ex, WM_IX, WM_OS, WM_PARENTS, WM_RQ, WM_TX,
};
use super::idb_range_d1p::{enqueue_mt, idb_err_event, idb_fire, idb_new_event, mint_idb_et};
use super::value_families::{build_iface, seal_iface};

pub(crate) fn idb_tx_external_refs() -> [RawCb; 17] {
    [
        cb_idb_queue_mt,
        cb_idb_complete_mt,
        cb_idb_abort_mt,
        cb_idb_snap_undo,
        cb_rq_result,
        cb_rq_error,
        cb_rq_source,
        cb_rq_tx,
        cb_rq_ready_state,
        cb_tx_store_names,
        cb_tx_mode,
        cb_tx_durability,
        cb_tx_db,
        cb_tx_error,
        cb_tx_abort,
        cb_tx_commit,
        cb_tx_object_store,
    ]
}

// ============================================================================
// Requests & Transactions
// ============================================================================

pub(super) fn idb_new_req<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cls_name: &str,
    source: Local<'_, v8::Value>,
    tx_opt: Option<Local<'_, v8::Object>>,
) -> Option<Local<'s, v8::Object>> {
    let r = mint_idb_et(scope, global, cls_name)?;
    let wm = idb_wm(scope, global, WM_RQ)?;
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
    wm_set(scope, wm, r.into(), rs.into());
    if let Some(tx) = tx_opt {
        if let Some(parents) = idb_wm(scope, global, WM_PARENTS) {
            wm_set(scope, parents, r.into(), tx.into());
        }
    }
    Some(r)
}

unsafe extern "C" fn cb_idb_queue_mt(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(req) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(produce) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(rs) = idb_wm(scope, global, WM_RQ)
        .and_then(|wm| wm_get(scope, wm, req.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let tx_opt = get_prop(scope, rs, "tx")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let t_opt = tx_opt.and_then(|tx| {
        idb_wm(scope, global, WM_TX)
            .and_then(|wm| wm_get(scope, wm, tx.into()))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    });

    let aborted = t_opt
        .is_some_and(|t| get_prop(scope, t, "aborted").is_some_and(|v| v.boolean_value(scope)));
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
    let tru = v8::Boolean::new(scope, true);
    set_prop(scope, rs, "done", tru.into());

    if let Some(err) = err_opt {
        let undef = v8::undefined(scope);
        set_prop(scope, rs, "error", err);
        set_prop(scope, rs, "result", undef.into());
        if let Some(ev) = idb_err_event(scope, global) {
            let listener_threw =
                super::idb_range_d1p::idb_fire_in_tx(scope, global, req, ev, tx_opt, t_opt);
            let prevented =
                get_prop(scope, ev, "defaultPrevented").is_some_and(|v| v.boolean_value(scope));
            if !listener_threw {
                if let (Some(tx), Some(t)) = (tx_opt, t_opt) {
                    let still_open = !get_prop(scope, t, "aborted")
                        .is_some_and(|v| v.boolean_value(scope))
                        && !get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope));
                    if !prevented && still_open {
                        idb_abort(scope, global, tx, Some(err));
                    }
                }
            }
        }
    } else if let Some(ev) = idb_new_event(scope, global, "success", false, false) {
        let _ = super::idb_range_d1p::idb_fire_in_tx(scope, global, req, ev, tx_opt, t_opt);
    }

    if let (Some(tx), Some(t)) = (tx_opt, t_opt) {
        if get_prop(scope, rs, "done").is_some_and(|v| v.boolean_value(scope)) {
            if let Some(live) =
                get_prop(scope, t, "live").and_then(|v| Local::<v8::Set>::try_from(v).ok())
            {
                let _ = live.delete(scope, req.into());
            }
        }
        idb_maybe_complete(scope, global, tx);
    }
}

fn idb_tx_overlaps(
    scope: &mut v8::PinScope<'_, '_>,
    a: Local<'_, v8::Object>,
    b: Local<'_, v8::Object>,
) -> bool {
    let mode_a = get_prop(scope, a, "mode")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let mode_b = get_prop(scope, b, "mode")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if mode_a == "readonly" && mode_b == "readonly" {
        return false;
    }
    let Some(sa) = get_prop(scope, a, "scope").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return false;
    };
    let Some(sb) = get_prop(scope, b, "scope").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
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
    global: Local<'_, v8::Object>,
    tx: Local<'_, v8::Object>,
    t: Local<'_, v8::Object>,
) -> bool {
    let Some(rec) = get_prop(scope, t, "rec").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let Some(q) =
        get_prop(scope, rec, "activeTx").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return false;
    };
    let Some(wm) = idb_wm(scope, global, WM_TX) else {
        return false;
    };
    for i in 0..q.length() {
        let Some(other_tx) = q
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if other_tx.strict_equals(tx.into()) {
            break;
        }
        let Some(ot) =
            wm_get(scope, wm, other_tx.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let done = get_prop(scope, ot, "done").is_some_and(|v| v.boolean_value(scope));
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
    let Some(rec) = get_prop(scope, t, "rec").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(q) =
        get_prop(scope, rec, "activeTx").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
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
    let Some(wm) = idb_wm(scope, global, WM_TX) else {
        return;
    };
    for i in 0..kept.length() {
        let Some(tx2) = kept
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(t2) =
            wm_get(scope, wm, tx2.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if idb_tx_blocked(scope, global, tx2, t2) {
            continue;
        }
        if let Some(wq) =
            get_prop(scope, t2, "waitQ").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if wq.length() > 0 {
                let empty = v8::Array::new(scope, 0);
                set_prop(scope, t2, "waitQ", empty.into());
                for j in 0..wq.length() {
                    if let Some(ctx) = wq.get_index(scope, j) {
                        enqueue_mt(scope, cb_idb_queue_mt, ctx);
                    }
                }
            }
        }
        idb_maybe_complete(scope, global, tx2);
    }
}

pub(super) fn idb_queue(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    req: Local<'_, v8::Object>,
    produce: Local<'_, v8::Function>,
) {
    let ctx = v8::Array::new(scope, 2);
    ctx.set_index(scope, 0, req.into());
    ctx.set_index(scope, 1, produce.into());
    if let Some(rs) = idb_wm(scope, global, WM_RQ)
        .and_then(|wm| wm_get(scope, wm, req.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(tx) = get_prop(scope, rs, "tx")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(t) = idb_wm(scope, global, WM_TX)
                .and_then(|wm| wm_get(scope, wm, tx.into()))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(live) =
                    get_prop(scope, t, "live").and_then(|v| Local::<v8::Set>::try_from(v).ok())
                {
                    let _ = live.add(scope, req.into());
                }
                if idb_tx_blocked(scope, global, tx, t) {
                    if let Some(wq) = get_prop(scope, t, "waitQ")
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        wq.set_index(scope, wq.length(), ctx.into());
                        return;
                    }
                }
            }
        }
    }
    enqueue_mt(scope, cb_idb_queue_mt, ctx.into());
}

unsafe extern "C" fn cb_idb_complete_mt(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(tx) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(t) = idb_wm(scope, global, WM_TX)
        .and_then(|wm| wm_get(scope, wm, tx.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let fls = v8::Boolean::new(scope, false);
    set_prop(scope, t, "completeQueued", fls.into());
    let done = get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope));
    let aborted = get_prop(scope, t, "aborted").is_some_and(|v| v.boolean_value(scope));
    let live_sz = get_prop(scope, t, "live")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .map(|s| s.size())
        .unwrap_or(0);
    if done || aborted || live_sz > 0 {
        return;
    }
    let tru = v8::Boolean::new(scope, true);
    set_prop(scope, t, "done", tru.into());
    freeze_vc_tx_scope(scope, t);
    if get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "readwrite") {
        if let Some(rec) =
            get_prop(scope, t, "rec").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            super::idb_range_d1p::idb_persist_meta(scope, global, rec);
        }
    }
    if let Some(ev) = idb_new_event(scope, global, "complete", false, false) {
        idb_fire(scope, tx, ev);
    }
    if let Some(on_done) =
        get_prop(scope, t, "onDone").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let how = v8_str(scope, "complete");
        let undef = v8::undefined(scope);
        let _ = on_done.call(scope, undef.into(), &[how.into()]);
    }
    idb_tx_release(scope, global, tx, t);
}

pub(super) fn idb_maybe_complete(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    tx: Local<'_, v8::Object>,
) {
    let Some(t) = idb_wm(scope, global, WM_TX)
        .and_then(|wm| wm_get(scope, wm, tx.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let done = get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope));
    let aborted = get_prop(scope, t, "aborted").is_some_and(|v| v.boolean_value(scope));
    let cq = get_prop(scope, t, "completeQueued").is_some_and(|v| v.boolean_value(scope));
    let live_sz = get_prop(scope, t, "live")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .map(|s| s.size())
        .unwrap_or(0);
    if done || aborted || live_sz > 0 || cq || idb_tx_blocked(scope, global, tx, t) {
        return;
    }
    let tru = v8::Boolean::new(scope, true);
    set_prop(scope, t, "completeQueued", tru.into());
    let committing = get_prop(scope, t, "committing").is_some_and(|v| v.boolean_value(scope));
    if committing {
        enqueue_mt(scope, cb_idb_complete_mt, tx.into());
        return;
    }
    // Schedule auto-commit in a macrotask (setTimeout 0) so chained microtasks
    // (Promise.then / async-await after request `success`) keep the transaction
    // active per W3C IndexedDB §2.7 before the transaction commits.
    let scheduled_macro = v8::Function::builder_raw(cb_idb_complete_mt)
        .data(tx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
        .and_then(|f| {
            let st = get_prop(scope, global, "setTimeout")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let zero = v8::Integer::new(scope, 0);
            st.call(scope, global.into(), &[f.into(), zero.into()])
        })
        .is_some();
    if !scheduled_macro {
        enqueue_mt(scope, cb_idb_complete_mt, tx.into());
    }
}

unsafe extern "C" fn cb_idb_abort_mt(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(tx) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(t) = idb_wm(scope, global, WM_TX)
        .and_then(|wm| wm_get(scope, wm, tx.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let tru = v8::Boolean::new(scope, true);
    set_prop(scope, t, "done", tru.into());
    if let Some(ev) = idb_new_event(scope, global, "abort", true, false) {
        idb_fire(scope, tx, ev);
    }
    if let Some(on_done) =
        get_prop(scope, t, "onDone").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let how = v8_str(scope, "abort");
        let undef = v8::undefined(scope);
        let _ = on_done.call(scope, undef.into(), &[how.into()]);
    }
    idb_tx_release(scope, global, tx, t);
}

pub(super) fn idb_abort(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    tx: Local<'_, v8::Object>,
    error: Option<Local<'_, v8::Value>>,
) {
    let Some(t) = idb_wm(scope, global, WM_TX)
        .and_then(|wm| wm_get(scope, wm, tx.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "aborted").is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tru = v8::Boolean::new(scope, true);
    set_prop(scope, t, "aborted", tru.into());
    let err_v: Local<v8::Value> = error.unwrap_or_else(|| v8::null(scope).into());
    set_prop(scope, t, "error", err_v);

    if let Some(undo) =
        get_prop(scope, t, "undo").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let len = undo.length();
        for i in (0..len).rev() {
            if let Some(uf) = undo
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                v8::tc_scope!(let tc, scope);
                let undef = v8::undefined(tc);
                let _ = uf.call(tc, undef.into(), &[]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
        }
        let z = v8::Integer::new(scope, 0);
        set_prop(scope, undo.into(), "length", z.into());
    }
    freeze_vc_tx_scope(scope, t);
    enqueue_mt(scope, cb_idb_abort_mt, tx.into());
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
    if let Some(stores) = get_prop(scope, t, "rec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|r| get_prop(scope, r, "stores"))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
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

unsafe extern "C" fn cb_idb_snap_undo(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(tag) = ctx
        .get_index(scope, 0)
        .filter(|v| v.is_int32())
        .and_then(|v| v.int32_value(scope))
    {
        match tag {
            1 => {
                // Undo store creation: [1, os_bag]
                if let Some(os) = ctx
                    .get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let tru = v8::Boolean::new(scope, true);
                    set_prop(scope, os, "deleted", tru.into());
                    mark_os_indexes_deleted(scope, global, os, true, false);
                }
            }
            2 => {
                // Undo store deletion: [2, os_bag]
                if let Some(os) = ctx
                    .get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if !get_prop(scope, os, "createdInTx").is_some_and(|v| v.boolean_value(scope)) {
                        let fls = v8::Boolean::new(scope, false);
                        set_prop(scope, os, "deleted", fls.into());
                        mark_os_indexes_deleted(scope, global, os, false, true);
                    }
                }
            }
            3 => {
                // Undo store rename: [3, os_bag, srec, old_name]
                if let (Some(os), Some(srec), Some(old_n)) = (
                    ctx.get_index(scope, 1)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    ctx.get_index(scope, 2)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    ctx.get_index(scope, 3),
                ) {
                    if !get_prop(scope, os, "createdInTx").is_some_and(|v| v.boolean_value(scope)) {
                        set_prop(scope, srec, "name", old_n);
                        set_prop(scope, os, "name", old_n);
                    }
                }
            }
            4 => {
                // Undo index rename: [4, ix_bag, irec, old_name]
                if let (Some(ix), Some(irec), Some(old_n)) = (
                    ctx.get_index(scope, 1)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    ctx.get_index(scope, 2)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    ctx.get_index(scope, 3),
                ) {
                    if !get_prop(scope, ix, "createdInTx").is_some_and(|v| v.boolean_value(scope)) {
                        set_prop(scope, irec, "name", old_n);
                        set_prop(scope, ix, "name", old_n);
                    }
                }
            }
            _ => {}
        }
        return;
    }
    let (Some(srec), Some(d), Some(sq)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1),
        ctx.get_index(scope, 2),
    ) else {
        return;
    };
    set_prop(scope, srec, "data", d);
    set_prop(scope, srec, "seq", sq);
}

pub(super) fn mark_os_indexes_deleted(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    os: Local<'_, v8::Object>,
    deleted: bool,
    skip_created_in_tx: bool,
) {
    let Some(ixs) = get_prop(scope, os, "ixs").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let Some(ix_wm) = idb_wm(scope, global, WM_IX) else {
        return;
    };
    let arr = ixs.as_array(scope);
    let mut i = 1u32;
    while i < arr.length() {
        if let Some(ix_bag) = arr
            .get_index(scope, i)
            .and_then(|inst| wm_get(scope, ix_wm, inst))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if !skip_created_in_tx
                || !get_prop(scope, ix_bag, "createdInTx").is_some_and(|v| v.boolean_value(scope))
            {
                let bv = v8::Boolean::new(scope, deleted);
                set_prop(scope, ix_bag, "deleted", bv.into());
            }
        }
        i += 2;
    }
}

pub(super) fn push_meta_undo(
    scope: &mut v8::PinScope<'_, '_>,
    t: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) {
    if let (Some(undo), Some(uf)) = (
        get_prop(scope, t, "undo").and_then(|v| Local::<v8::Array>::try_from(v).ok()),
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
    if let Ok(arr) = Local::<v8::Array>::try_from(kp) {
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

pub(super) fn idb_snap(
    scope: &mut v8::PinScope<'_, '_>,
    t: Local<'_, v8::Object>,
    srec: Local<'_, v8::Object>,
) {
    let Some(snapped) =
        get_prop(scope, t, "snapped").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    if snapped.has(scope, srec.into()).unwrap_or(false) {
        return;
    }
    let _ = snapped.add(scope, srec.into());
    let d_copy = v8::Map::new(scope);
    if let Some(orig) =
        get_prop(scope, srec, "data").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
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
        get_prop(scope, t, "undo").and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        v8::Function::builder_raw(cb_idb_snap_undo)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) {
        undo.set_index(scope, undo.length(), uf.into());
    }
}

pub(super) fn idb_new_tx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Object>,
    db: Local<'_, v8::Object>,
    names: &[Local<'_, v8::String>],
    mode: &str,
    durability: &str,
) -> Option<Local<'s, v8::Object>> {
    let tx = mint_idb_et(scope, global, "IDBTransaction")?;
    let wm = idb_wm(scope, global, WM_TX)?;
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
    set_prop(scope, t, "completeQueued", fls.into());
    set_prop(scope, t, "error", nul.into());
    set_prop(scope, t, "undo", undo.into());
    set_prop(scope, t, "snapped", snapped.into());
    set_prop(scope, t, "stores", stores.into());
    let wait_q = v8::Array::new(scope, 0);
    set_prop(scope, t, "waitQ", wait_q.into());
    set_prop(scope, t, "onDone", nul.into());
    set_prop(scope, t, "h", h.into());

    wm_set(scope, wm, tx.into(), t.into());
    if let Some(parents) = idb_wm(scope, global, WM_PARENTS) {
        wm_set(scope, parents, tx.into(), db.into());
    }
    let active_tx =
        get_prop(scope, rec, "activeTx").and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let active_tx = match active_tx {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            set_prop(scope, rec, "activeTx", a.into());
            a
        }
    };
    active_tx.set_index(scope, active_tx.length(), tx.into());
    idb_maybe_complete(scope, global, tx);
    Some(tx)
}

pub(super) fn idb_store_inst<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    tx: Local<'_, v8::Object>,
    srec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let t = idb_wm(scope, global, WM_TX)
        .and_then(|wm| wm_get(scope, wm, tx.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let stores = get_prop(scope, t, "stores").and_then(|v| Local::<v8::Map>::try_from(v).ok())?;
    if let Some(existing) = stores
        .get(scope, srec.into())
        .filter(|v| !v.is_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(existing);
    }
    let s = mint_proto_obj(scope, global, "IDBObjectStore")?;
    let wm = idb_wm(scope, global, WM_OS)?;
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
    wm_set(scope, wm, s.into(), os.into());
    let _ = stores.set(scope, srec.into(), s.into());
    Some(s)
}

pub(super) fn idb_index_inst<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    store: Local<'_, v8::Object>,
    irec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let os = idb_wm(scope, global, WM_OS)
        .and_then(|wm| wm_get(scope, wm, store.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let ixs = get_prop(scope, os, "ixs").and_then(|v| Local::<v8::Map>::try_from(v).ok())?;
    if let Some(existing) = ixs
        .get(scope, irec.into())
        .filter(|v| !v.is_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(existing);
    }
    let x = mint_proto_obj(scope, global, "IDBIndex")?;
    let wm = idb_wm(scope, global, WM_IX)?;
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
    wm_set(scope, wm, x.into(), ix.into());
    let _ = ixs.set(scope, irec.into(), x.into());
    Some(x)
}

// ============================================================================
// IDBRequest & IDBTransaction prototype callbacks
// ============================================================================

unsafe extern "C" fn cb_rq_result(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_RQ, args.this().into()) else {
        return;
    };
    if !get_prop(scope, s, "done").is_some_and(|v| v.boolean_value(scope)) {
        throw_idb_err(
            scope,
            global,
            "InvalidStateError",
            "Failed to read the 'result' property from 'IDBRequest': The request has not finished.",
        );
        return;
    }
    if let Some(r) = get_prop(scope, s, "result") {
        rv.set(r);
    }
}

unsafe extern "C" fn cb_rq_error(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_RQ, args.this().into()) else {
        return;
    };
    if !get_prop(scope, s, "done").is_some_and(|v| v.boolean_value(scope)) {
        throw_idb_err(
            scope,
            global,
            "InvalidStateError",
            "Failed to read the 'error' property from 'IDBRequest': The request has not finished.",
        );
        return;
    }
    if let Some(e) = get_prop(scope, s, "error") {
        rv.set(e);
    }
}

unsafe extern "C" fn cb_rq_source(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_RQ, args.this().into()) else {
        return;
    };
    if let Some(v) = get_prop(scope, s, "source") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_rq_tx(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_RQ, args.this().into()) else {
        return;
    };
    if let Some(v) = get_prop(scope, s, "tx") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_rq_ready_state(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_RQ, args.this().into()) else {
        return;
    };
    let done = get_prop(scope, s, "done").is_some_and(|v| v.boolean_value(scope));
    rv.set(v8_str(scope, if done { "done" } else { "pending" }).into());
}

unsafe extern "C" fn cb_tx_store_names(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if idb_brand(scope, global, WM_TX, args.this().into()).is_none() {
        return;
    }
    if let Some(sl) = idb_str_list(scope, global, 0, args.this().into()) {
        rv.set(sl);
    }
}

unsafe extern "C" fn cb_tx_mode(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(t) = idb_brand(scope, global, WM_TX, args.this().into()) else {
        return;
    };
    if let Some(v) = get_prop(scope, t, "mode") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_tx_durability(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(t) = idb_brand(scope, global, WM_TX, args.this().into()) else {
        return;
    };
    if let Some(v) = get_prop(scope, t, "durability") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_tx_db(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(t) = idb_brand(scope, global, WM_TX, args.this().into()) else {
        return;
    };
    if let Some(v) = get_prop(scope, t, "db") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_tx_error(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(t) = idb_brand(scope, global, WM_TX, args.this().into()) else {
        return;
    };
    if let Some(v) = get_prop(scope, t, "error") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_tx_abort(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(t) = idb_brand(scope, global, WM_TX, args.this().into()) else {
        return;
    };
    if get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "aborted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "committing").is_some_and(|v| v.boolean_value(scope))
    {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "abort",
            "IDBTransaction",
            "The transaction has finished.",
        );
        return;
    }
    idb_abort(scope, global, args.this(), None);
}

unsafe extern "C" fn cb_tx_commit(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(t) = idb_brand(scope, global, WM_TX, args.this().into()) else {
        return;
    };
    if get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "aborted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "committing").is_some_and(|v| v.boolean_value(scope))
    {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "commit",
            "IDBTransaction",
            "The transaction has finished.",
        );
        return;
    }
    let tru = v8::Boolean::new(scope, true);
    set_prop(scope, t, "committing", tru.into());
    idb_maybe_complete(scope, global, args.this());
}

unsafe extern "C" fn cb_tx_object_store(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(t) = idb_brand(scope, global, WM_TX, args.this().into()) else {
        return;
    };
    if !idb_argc(scope, args.length(), 1, "objectStore", "IDBTransaction") {
        return;
    }
    if get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "aborted").is_some_and(|v| v.boolean_value(scope))
    {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "objectStore",
            "IDBTransaction",
            "The transaction has finished.",
        );
        return;
    }
    let Some(nv) = js_to_v8_string(scope, args.get(0)) else {
        return;
    };
    let srec_opt = get_prop(scope, t, "rec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|r| get_prop(scope, r, "stores"))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .and_then(|m| m.get(scope, nv.into()))
        .filter(|v| !v.is_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let is_vc = get_prop(scope, t, "mode")
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "versionchange");
    let in_scope = is_vc
        || get_prop(scope, t, "scope")
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
            .is_some_and(|s| s.has(scope, nv.into()).unwrap_or(false));
    let Some(srec) = srec_opt.filter(|_| in_scope) else {
        throw_idb_ex(
            scope,
            global,
            "NotFoundError",
            "objectStore",
            "IDBTransaction",
            "The specified object store was not found.",
        );
        return;
    };
    if let Some(inst) = idb_store_inst(scope, global, args.this(), srec) {
        rv.set(inst.into());
    }
}

pub(super) fn install_idb_tx(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let et_ctor =
        get_prop(scope, global, "EventTarget").and_then(|v| Local::<v8::Object>::try_from(v).ok());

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
