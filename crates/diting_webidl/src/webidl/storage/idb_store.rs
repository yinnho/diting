//! Native `IDBObjectStore`.

use v8::{Local, PropertyAttribute, ReturnValue};

use super::idb_cursor::{
    idb_check_unique, idb_idx_keys, idb_list, idb_open_cursor, idb_query_args, idb_rows,
};
use super::idb_keys::{
    cb_idb_illegal_ctor, def_pub_method, idb_argc, idb_brand, idb_can_inject, idb_clone_key,
    idb_enc, idb_enum, idb_err, idb_extract_checked, idb_get_obj, idb_inject, idb_str_list,
    idb_valid_key_checked, idb_valid_path, js_to_string, js_to_v8_string, throw_idb_err,
    throw_idb_ex, IDB_DIRS, IDB_KEYERR, WM_IX, WM_OS, WM_TX,
};
use super::idb_range::{has_array_cycle, idb_clone, idb_in_range, idb_mk_record, idb_to_range};
use super::idb_tx::{
    idb_index_inst, idb_new_req, idb_queue, idb_queue_internal, idb_snap, push_meta_undo,
};
use crate::webidl::core::v8_util::{
    as_arr, as_map, as_obj, idx_bool, idx_f64, idx_i32, idx_map, idx_obj, idx_str_lossy, prop_arr,
    prop_bool, prop_f64, prop_map, prop_obj, prop_set, set_prop_bool, set_prop_f64, webidl_cb,
};
use crate::webidl::core::value_families::{build_iface, seal_iface};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, RawCb};
use crate::webidl::media::audio_nodes::def_acc_on;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_os_name_get, cb_os_name_set, cb_os_key_path, cb_os_index_names, cb_os_tx, cb_os_auto_inc,
    cb_os_put_or_add, cb_os_get_or_key, cb_os_get_all_kind, cb_os_count, cb_os_delete,
    cb_os_clear, cb_os_open_cursor_kind, cb_os_index, cb_os_create_index, cb_os_delete_index,
    cb_os_ix_undo, cb_os_ix_exec_step, cb_os_prod_dispatch,
);

// ============================================================================
// IDBObjectStore
// ============================================================================

fn idb_os<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    self_val: Local<'_, v8::Value>,
    meth: &str,
) -> Option<(
    Local<'s, v8::Object>,
    Local<'s, v8::Object>,
    Local<'s, v8::Object>,
)> {
    let s = idb_brand(scope, global, WM_OS, self_val)?;
    let tx = prop_obj(scope, s, "tx")?;
    let t = idb_get_obj(scope, WM_TX, tx.into())?;
    if prop_bool(scope, s, "deleted") {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            meth,
            "IDBObjectStore",
            "The object store has been deleted.",
        );
        return None;
    }
    if prop_bool(scope, t, "done")
        || prop_bool(scope, t, "aborted")
        || prop_bool(scope, t, "committing")
        || prop_bool(scope, t, "cloning")
        || !prop_bool(scope, t, "active")
    {
        throw_idb_ex(
            scope,
            global,
            "TransactionInactiveError",
            meth,
            "IDBObjectStore",
            "The transaction has finished.",
        );
        return None;
    }
    let srec = prop_obj(scope, s, "srec")?;
    Some((s, t, srec))
}

webidl_cb!(fn cb_os_name_get(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_OS, args.this().into())?;
    if let Some(nm) = get_prop(scope, s, "name")
        .or_else(|| prop_obj(scope, s, "srec").and_then(|sr| get_prop(scope, sr, "name")))
    {
        rv.set(nm);
    }
});

webidl_cb!(fn cb_os_name_set(scope, global, args) -> Option<()> {
    let s = idb_brand(scope, global, WM_OS, args.this().into())?;
    let (Some(tx), Some(srec)) = (get_prop(scope, s, "tx"), prop_obj(scope, s, "srec")) else {
        return None;
    };
    let t = idb_get_obj(scope, WM_TX, tx)?;
    if !get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "versionchange")
    {
        throw_idb_err(
            scope,
            global,
            "InvalidStateError",
            "Failed to set the 'name' property on 'IDBObjectStore': The database is not running a version change transaction.",
        );
        return None;
    }
    if prop_bool(scope, s, "deleted") {
        throw_idb_err(
            scope,
            global,
            "InvalidStateError",
            "Failed to set the 'name' property on 'IDBObjectStore': The object store has been deleted.",
        );
        return None;
    }
    if prop_bool(scope, t, "done")
        || prop_bool(scope, t, "aborted")
        || prop_bool(scope, t, "committing")
        || prop_bool(scope, t, "cloning")
        || !prop_bool(scope, t, "active")
    {
        throw_idb_err(
            scope,
            global,
            "TransactionInactiveError",
            "Failed to set the 'name' property on 'IDBObjectStore': The transaction is not active.",
        );
        return None;
    }
    let nv = js_to_v8_string(scope, args.get(0))?;
    let cur_k = get_prop(scope, srec, "name").unwrap_or_else(|| v8_str(scope, "").into());
    if cur_k.strict_equals(nv.into()) {
        return None;
    }
    let stores = prop_obj(scope, t, "rec")
        .and_then(|r| get_prop(scope, r, "stores"))
        .and_then(as_map)?;
    if stores.has(scope, nv.into()).unwrap_or(false) {
        throw_idb_err(
            scope,
            global,
            "ConstraintError",
            "Failed to set the 'name' property on 'IDBObjectStore': An object store with the specified name already exists.",
        );
        return None;
    }
    let uctx = v8::Array::new(scope, 4);
    uctx.set_index(scope, 0, v8::Integer::new(scope, 3).into());
    uctx.set_index(scope, 1, s.into());
    uctx.set_index(scope, 2, srec.into());
    uctx.set_index(scope, 3, cur_k);
    push_meta_undo(scope, t, uctx);
    let _ = stores.delete(scope, cur_k);
    set_prop(scope, srec, "name", nv.into());
    set_prop(scope, s, "name", nv.into());
    let _ = stores.set(scope, nv.into(), srec.into());
    if let Some(sc) = prop_set(scope, t, "scope") {
        let _ = sc.delete(scope, cur_k);
        let _ = sc.add(scope, nv.into());
    }
});

webidl_cb!(fn cb_os_key_path(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_OS, args.this().into())?;
    if let Some(kp) = get_prop(scope, s, "keyPath")
        .or_else(|| prop_obj(scope, s, "srec").and_then(|sr| get_prop(scope, sr, "keyPath")))
    {
        rv.set(kp);
    }
});

webidl_cb!(fn cb_os_index_names(scope, global, args, mut rv) {
    if idb_brand(scope, global, WM_OS, args.this().into()).is_none() {
        return;
    }
    if let Some(sl) = idb_str_list(scope, global, 2, args.this().into()) {
        rv.set(sl);
    }
});

webidl_cb!(fn cb_os_tx(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_OS, args.this().into())?;
    if let Some(tx) = get_prop(scope, s, "tx") {
        rv.set(tx);
    }
});

webidl_cb!(fn cb_os_auto_inc(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_OS, args.this().into())?;
    let ai = prop_obj(scope, s, "srec")
        .and_then(|sr| get_prop(scope, sr, "autoIncrement"))
        .is_some_and(|v| v.boolean_value(scope));
    rv.set_bool(ai);
});

// Producer dispatcher for async `IDBObjectStore` request settlement:
// op 0: put/add, 1: get, 2: getKey, 3: getAll, 4: getAllKeys, 5: getAllRecords,
// 6: count, 7: delete, 8: clear
webidl_cb!(fn cb_os_prod_dispatch(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let op = idx_i32(scope, ctx, 0).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let srec = idx_obj(scope, ctx, 1)?;

    match op {
        0 => {
            // [0, srec, t, clone, explicit, noOverwrite]
            let (Some(t), Some(clone), Some(explicit)) = (
                idx_obj(scope, ctx, 2),
                ctx.get_index(scope, 3),
                ctx.get_index(scope, 4),
            ) else {
                return None;
            };
            let no_overwrite = idx_bool(scope, ctx, 5);
            let ai = prop_bool(scope, srec, "autoIncrement");
            let prev_seq = prop_f64(scope, srec, "seq").unwrap_or(0.0);
            let k: Local<v8::Value> = if !explicit.is_undefined() {
                let ck = idb_clone_key(scope, explicit);
                if ck.is_number() && ai {
                    let nf = ck.number_value(scope).unwrap_or(0.0).floor();
                    if nf > prev_seq {
                        idb_snap(scope, t, srec);
                        let new_seq = nf.min(9007199254740992.0);
                        set_prop_f64(scope, srec, "seq", new_seq);
                    }
                }
                ck
            } else {
                if prev_seq >= 9007199254740992.0 {
                    throw_idb_err(
                        scope,
                        global,
                        "ConstraintError",
                        "The key generator has reached its maximum value.",
                    );
                    return None;
                }
                idb_snap(scope, t, srec);
                let next_seq = prev_seq + 1.0;
                let sv = v8::Number::new(scope, next_seq);
                set_prop(scope, srec, "seq", sv.into());
                if let Some(kp) =
                    get_prop(scope, srec, "keyPath").filter(|v| !v.is_null_or_undefined())
                {
                    idb_inject(scope, kp, clone, sv.into());
                }
                sv.into()
            };
            let enc = idb_enc(scope, k);
            let data = prop_map(scope, srec, "data")?;
            let es = v8_str(scope, &enc);
            if no_overwrite && data.has(scope, es.into()).unwrap_or(false) {
                set_prop_f64(scope, srec, "seq", prev_seq);
                throw_idb_err(
                    scope,
                    global,
                    "ConstraintError",
                    "Key already exists in the object store.",
                );
                return None;
            }
            if let Some(msg) = idb_check_unique(scope, global, srec, clone, &enc) {
                set_prop_f64(scope, srec, "seq", prev_seq);
                throw_idb_err(scope, global, "ConstraintError", &msg);
                return None;
            }
            idb_snap(scope, t, srec);
            let row = v8::Object::new(scope);
            set_prop(scope, row, "key", k);
            set_prop(scope, row, "value", clone);
            let _ = data.set(scope, es.into(), row.into());
            rv.set(idb_clone_key(scope, k));
        }
        1 | 2 => {
            // [1/2, srec, range]
            let range = ctx
                .get_index(scope, 2)
                .filter(|v| !v.is_null_or_undefined())
                .and_then(as_obj);
            for r in idb_rows(scope, srec) {
                let rk = get_prop(scope, r, "key").unwrap_or_else(|| v8::undefined(scope).into());
                if idb_in_range(scope, global, range, rk) {
                    if op == 1 {
                        let val = get_prop(scope, r, "value")
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        if let Some(cl) = idb_clone(scope, global, val, "get", "IDBObjectStore") {
                            rv.set(cl);
                        }
                    } else {
                        rv.set(idb_clone_key(scope, rk));
                    }
                    return None;
                }
            }
            rv.set_undefined();
        }
        3..=5 => {
            // [3/4/5, srec, range, n, dir]
            let range = ctx
                .get_index(scope, 2)
                .filter(|v| !v.is_null_or_undefined())
                .and_then(as_obj);
            let n = idx_f64(scope, ctx, 3)
                .map(|x| {
                    if x.is_infinite() {
                        usize::MAX
                    } else {
                        x as usize
                    }
                })
                .unwrap_or(usize::MAX);
            let dir = idx_str_lossy(scope, ctx, 4).unwrap_or_else(|| "next".to_string());
            let raw_rows = idb_rows(scope, srec);
            let rows = idb_list(scope, global, raw_rows, range, &dir);
            let take_n = rows.len().min(n);
            let out = v8::Array::new(scope, take_n as i32);
            for (i, r) in rows.into_iter().take(take_n).enumerate() {
                let rk = get_prop(scope, r, "key").unwrap_or_else(|| v8::undefined(scope).into());
                let val =
                    get_prop(scope, r, "value").unwrap_or_else(|| v8::undefined(scope).into());
                let elem: Local<v8::Value> = if op == 3 {
                    let cl = idb_clone(scope, global, val, "getAll", "IDBObjectStore")?;
                    cl
                } else if op == 4 {
                    idb_clone_key(scope, rk)
                } else {
                    let ck1 = idb_clone_key(scope, rk);
                    let ck2 = idb_clone_key(scope, rk);
                    let cl = idb_clone(scope, global, val, "getAllRecords", "IDBObjectStore")?;
                    let rec = idb_mk_record(scope, global, ck1, ck2, cl)?;
                    rec.into()
                };
                out.set_index(scope, i as u32, elem);
            }
            rv.set(out.into());
        }
        6 => {
            // [6, srec, range]
            let range = ctx
                .get_index(scope, 2)
                .filter(|v| !v.is_null_or_undefined())
                .and_then(as_obj);
            let cnt = if range.is_some() {
                idb_rows(scope, srec)
                    .into_iter()
                    .filter(|r| {
                        let rk = get_prop(scope, *r, "key")
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        idb_in_range(scope, global, range, rk)
                    })
                    .count()
            } else {
                prop_map(scope, srec, "data").map(|m| m.size()).unwrap_or(0)
            };
            rv.set_uint32(cnt as u32);
        }
        7 => {
            // [7, srec, t, range]
            let t = idx_obj(scope, ctx, 2)?;
            let range = ctx
                .get_index(scope, 3)
                .filter(|v| !v.is_null_or_undefined())
                .and_then(as_obj);
            idb_snap(scope, t, srec);
            if let Some(data) = prop_map(scope, srec, "data") {
                for r in idb_rows(scope, srec) {
                    let rk =
                        get_prop(scope, r, "key").unwrap_or_else(|| v8::undefined(scope).into());
                    if idb_in_range(scope, global, range, rk) {
                        let enc = idb_enc(scope, rk);
                        let es = v8_str(scope, &enc);
                        let _ = data.delete(scope, es.into());
                    }
                }
            }
            rv.set_undefined();
        }
        8 => {
            // [8, srec, t]
            let t = idx_obj(scope, ctx, 2)?;
            idb_snap(scope, t, srec);
            if let Some(data) = prop_map(scope, srec, "data") {
                data.clear();
            }
            rv.set_undefined();
        }
        _ => {}
    }
});

fn os_queue_op(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    store: Local<'_, v8::Object>,
    tx: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    rv: &mut ReturnValue<'_, v8::Value>,
) {
    let Some(req) = idb_new_req(scope, global, "IDBRequest", store.into(), Some(tx)) else {
        return;
    };
    if let Some(pf) = v8::Function::builder_raw(cb_os_prod_dispatch)
        .data(ctx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        idb_queue(scope, global, req, pf);
    }
    rv.set(req.into());
}

webidl_cb!(fn cb_os_put_or_add(scope, global, args, mut rv) -> Option<()> {
    let no_overwrite = args.data().int32_value(scope).unwrap_or(0) != 0;
    let meth = if no_overwrite { "add" } else { "put" };
    if !idb_argc(scope, args.length(), 1, meth, "IDBObjectStore") {
        return None;
    }
    let (s, t, srec) = idb_os(scope, global, args.this().into(), meth)?;
    if get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "readonly") {
        throw_idb_ex(
            scope,
            global,
            "ReadOnlyError",
            meth,
            "IDBObjectStore",
            "The transaction is read-only.",
        );
        return None;
    }
    set_prop_bool(scope, t, "cloning", true);
    let (clone_opt, caught_exc) = {
        v8::tc_scope!(let tc, scope);
        let c = idb_clone(tc, global, args.get(0), meth, "IDBObjectStore");
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            (None, ex)
        } else {
            (c, None)
        }
    };
    set_prop_bool(scope, t, "cloning", false);
    if let Some(ex) = caught_exc {
        scope.throw_exception(ex);
        return None;
    }
    let clone = clone_opt?;
    let key = args.get(1);
    let kp = get_prop(scope, srec, "keyPath").unwrap_or_else(|| v8::null(scope).into());
    let ai = prop_bool(scope, srec, "autoIncrement");

    let mut explicit: Local<v8::Value> = v8::undefined(scope).into();
    if !kp.is_null_or_undefined() {
        if !key.is_undefined() {
            throw_idb_ex(
                scope,
                global,
                "DataError",
                meth,
                "IDBObjectStore",
                "The object store uses in-line keys and the key parameter was provided.",
            );
            return None;
        }
        let Ok(extracted) = idb_extract_checked(scope, global, kp, clone) else {
            return None;
        };
        match extracted {
            None => {
                if !ai {
                    throw_idb_ex(
                        scope,
                        global,
                        "DataError",
                        meth,
                        "IDBObjectStore",
                        "Evaluating the object store's key path did not yield a value.",
                    );
                    return None;
                }
                if !idb_can_inject(scope, global, kp, clone) {
                    throw_idb_ex(
                        scope,
                        global,
                        "DataError",
                        meth,
                        "IDBObjectStore",
                        "A generated key could not be inserted into the value using the key path.",
                    );
                    return None;
                }
            }
            Some(kv) => {
                let mut seen = Vec::new();
                match idb_valid_key_checked(scope, kv, &mut seen) {
                    Ok(true) => {}
                    Ok(false) => {
                        throw_idb_ex(
                            scope,
                            global,
                            "DataError",
                            meth,
                            "IDBObjectStore",
                            "Evaluating the object store's key path yielded a value that is not a valid key.",
                        );
                        return None;
                    }
                    Err(()) => return None,
                }
                explicit = idb_clone_key(scope, kv);
            }
        }
    } else if !key.is_undefined() {
        let mut seen = Vec::new();
        match idb_valid_key_checked(scope, key, &mut seen) {
            Ok(true) => {}
            Ok(false) => {
                throw_idb_ex(
                    scope,
                    global,
                    "DataError",
                    meth,
                    "IDBObjectStore",
                    IDB_KEYERR,
                );
                return None;
            }
            Err(()) => return None,
        }
        explicit = idb_clone_key(scope, key);
    } else if !ai {
        throw_idb_ex(
            scope,
            global,
            "DataError",
            meth,
            "IDBObjectStore",
            "The object store uses out-of-line keys and has no key generator and the key parameter was not provided.",
        );
        return None;
    }

    let tx = prop_obj(scope, s, "tx")?;
    let ctx = v8::Array::new(scope, 6);
    ctx.set_index(scope, 0, v8::Integer::new(scope, 0).into());
    ctx.set_index(scope, 1, srec.into());
    ctx.set_index(scope, 2, t.into());
    ctx.set_index(scope, 3, clone);
    ctx.set_index(scope, 4, explicit);
    ctx.set_index(scope, 5, v8::Boolean::new(scope, no_overwrite).into());
    os_queue_op(scope, global, args.this(), tx, ctx, &mut rv);
});

webidl_cb!(fn cb_os_get_or_key(scope, global, args, mut rv) -> Option<()> {
    let op = args.data().int32_value(scope).unwrap_or(1);
    let meth = if op == 2 { "getKey" } else { "get" };
    if !idb_argc(scope, args.length(), 1, meth, "IDBObjectStore") {
        return None;
    }
    let (s, _, srec) = idb_os(scope, global, args.this().into(), meth)?;
    let Ok(range) = idb_to_range(scope, global, args.get(0), meth, "IDBObjectStore", true) else {
        return None;
    };
    let tx = prop_obj(scope, s, "tx")?;
    let ctx = v8::Array::new(scope, 3);
    ctx.set_index(scope, 0, v8::Integer::new(scope, op).into());
    ctx.set_index(scope, 1, srec.into());
    let rv_v: Local<v8::Value> = range
        .map(|r| r.into())
        .unwrap_or_else(|| v8::null(scope).into());
    ctx.set_index(scope, 2, rv_v);
    os_queue_op(scope, global, args.this(), tx, ctx, &mut rv);
});

webidl_cb!(fn cb_os_get_all_kind(scope, global, args, mut rv) -> Option<()> {
    let op = args.data().int32_value(scope).unwrap_or(3);
    let (meth, records_mode) = match op {
        4 => ("getAllKeys", false),
        5 => ("getAllRecords", true),
        _ => ("getAll", false),
    };
    let (s, _, srec) = idb_os(scope, global, args.this().into(), meth)?;
    let (a0, a1) = if records_mode {
        let o = if args.get(0).is_undefined() {
            v8::Object::new(scope).into()
        } else {
            args.get(0)
        };
        (o, v8::undefined(scope).into())
    } else {
        (args.get(0), args.get(1))
    };
    let (range, n, dir) = idb_query_args(scope, global, a0, a1, meth, "IDBObjectStore")?;
    let tx = prop_obj(scope, s, "tx")?;
    let ctx = v8::Array::new(scope, 5);
    ctx.set_index(scope, 0, v8::Integer::new(scope, op).into());
    ctx.set_index(scope, 1, srec.into());
    let rv_v: Local<v8::Value> = range
        .map(|r| r.into())
        .unwrap_or_else(|| v8::null(scope).into());
    ctx.set_index(scope, 2, rv_v);
    let nv = v8::Number::new(
        scope,
        if n == usize::MAX {
            f64::INFINITY
        } else {
            n as f64
        },
    );
    ctx.set_index(scope, 3, nv.into());
    let dv = v8_str(scope, &dir);
    ctx.set_index(scope, 4, dv.into());
    os_queue_op(scope, global, args.this(), tx, ctx, &mut rv);
});

webidl_cb!(fn cb_os_count(scope, global, args, mut rv) -> Option<()> {
    let (s, _, srec) = idb_os(scope, global, args.this().into(), "count")?;
    let Ok(range) = idb_to_range(scope, global, args.get(0), "count", "IDBObjectStore", false)
    else {
        return None;
    };
    let tx = prop_obj(scope, s, "tx")?;
    let ctx = v8::Array::new(scope, 3);
    ctx.set_index(scope, 0, v8::Integer::new(scope, 6).into());
    ctx.set_index(scope, 1, srec.into());
    let rv_v: Local<v8::Value> = range
        .map(|r| r.into())
        .unwrap_or_else(|| v8::null(scope).into());
    ctx.set_index(scope, 2, rv_v);
    os_queue_op(scope, global, args.this(), tx, ctx, &mut rv);
});

webidl_cb!(fn cb_os_delete(scope, args, mut rv) -> Option<()> {
    if !idb_argc(scope, args.length(), 1, "delete", "IDBObjectStore") {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let (s, t, srec) = idb_os(scope, global, args.this().into(), "delete")?;
    if get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "readonly") {
        throw_idb_ex(
            scope,
            global,
            "ReadOnlyError",
            "delete",
            "IDBObjectStore",
            "The transaction is read-only.",
        );
        return None;
    }
    let Ok(range) = idb_to_range(scope, global, args.get(0), "delete", "IDBObjectStore", true)
    else {
        return None;
    };
    let tx = prop_obj(scope, s, "tx")?;
    let ctx = v8::Array::new(scope, 4);
    ctx.set_index(scope, 0, v8::Integer::new(scope, 7).into());
    ctx.set_index(scope, 1, srec.into());
    ctx.set_index(scope, 2, t.into());
    let rv_v: Local<v8::Value> = range
        .map(|r| r.into())
        .unwrap_or_else(|| v8::null(scope).into());
    ctx.set_index(scope, 3, rv_v);
    os_queue_op(scope, global, args.this(), tx, ctx, &mut rv);
});

webidl_cb!(fn cb_os_clear(scope, global, args, mut rv) -> Option<()> {
    let (s, t, srec) = idb_os(scope, global, args.this().into(), "clear")?;
    if get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "readonly") {
        throw_idb_ex(
            scope,
            global,
            "ReadOnlyError",
            "clear",
            "IDBObjectStore",
            "The transaction is read-only.",
        );
        return None;
    }
    let tx = prop_obj(scope, s, "tx")?;
    let ctx = v8::Array::new(scope, 3);
    ctx.set_index(scope, 0, v8::Integer::new(scope, 8).into());
    ctx.set_index(scope, 1, srec.into());
    ctx.set_index(scope, 2, t.into());
    os_queue_op(scope, global, args.this(), tx, ctx, &mut rv);
});

webidl_cb!(fn cb_os_open_cursor_kind(scope, global, args, mut rv) -> Option<()> {
    let key_only = args.data().int32_value(scope).unwrap_or(0) != 0;
    let meth = if key_only { "openKeyCursor" } else { "openCursor" };
    let (s, _, srec) = idb_os(scope, global, args.this().into(), meth)?;
    let Ok(range) = idb_to_range(scope, global, args.get(0), meth, "IDBObjectStore", false) else {
        return None;
    };
    let dir = if args.get(1).is_undefined() {
        "next".to_string()
    } else {
        let ctx = format!("Failed to execute '{meth}' on 'IDBObjectStore': ");
        let d = idb_enum(scope, args.get(1), &IDB_DIRS, "IDBCursorDirection", &ctx)?;
        d
    };
    let tx = prop_obj(scope, s, "tx")?;
    if let Some(req) = idb_open_cursor(
        scope,
        global,
        args.this(),
        tx,
        range,
        &dir,
        key_only,
        srec,
        None,
        s,
        None,
    ) {
        rv.set(req.into());
    }
});

webidl_cb!(fn cb_os_index(scope, args, mut rv) -> Option<()> {
    if !idb_argc(scope, args.length(), 1, "index", "IDBObjectStore") {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let s = idb_brand(scope, global, WM_OS, args.this().into())?;
    if prop_bool(scope, s, "deleted") {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "index",
            "IDBObjectStore",
            "The object store has been deleted.",
        );
        return None;
    }
    let tx_done = get_prop(scope, s, "tx")
        .and_then(|tx| idb_get_obj(scope, WM_TX, tx))
        .is_some_and(|t| {
            prop_bool(scope, t, "done")
                || prop_bool(scope, t, "aborted")
                || prop_bool(scope, t, "committing")
        });
    if tx_done {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "index",
            "IDBObjectStore",
            "The transaction has finished.",
        );
        return None;
    }
    let nv = js_to_v8_string(scope, args.get(0))?;
    let irec_opt = prop_obj(scope, s, "srec")
        .and_then(|sr| get_prop(scope, sr, "indexes"))
        .and_then(as_map)
        .and_then(|m| m.get(scope, nv.into()))
        .filter(|v| !v.is_undefined())
        .and_then(as_obj);
    let Some(irec) = irec_opt else {
        throw_idb_ex(
            scope,
            global,
            "NotFoundError",
            "index",
            "IDBObjectStore",
            "The specified index was not found.",
        );
        return None;
    };
    if let Some(inst) = idb_index_inst(scope, global, args.this(), irec) {
        rv.set(inst.into());
    }
});

webidl_cb!(fn cb_os_ix_undo(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let (Some(ixs), Some(nv)) = (idx_map(scope, ctx, 0), ctx.get_index(scope, 1)) else {
        return None;
    };
    let ix_bag = idx_obj(scope, ctx, 3);
    let exec_ixs = idx_map(scope, ctx, 4);
    if let Some(irec) = ctx.get_index(scope, 2).filter(|v| !v.is_undefined()) {
        // Undo deleteIndex: restore in maps & un-delete unless created in this tx
        let _ = ixs.set(scope, nv, irec);
        if let Some(ex) = exec_ixs {
            let _ = ex.set(scope, nv, irec);
        }
        if let Some(bag) = ix_bag {
            if !prop_bool(scope, bag, "createdInTx") {
                set_prop_bool(scope, bag, "deleted", false);
            }
        }
    } else {
        // Undo createIndex: remove from maps & mark index handle deleted
        let _ = ixs.delete(scope, nv);
        if let Some(ex) = exec_ixs {
            let _ = ex.delete(scope, nv);
        }
        if let Some(bag) = ix_bag {
            set_prop_bool(scope, bag, "deleted", true);
        }
    }
});

// Queued execution step for createIndex (op=0) / deleteIndex (op=1):
// validates existing rows against unique constraint at FIFO position in the tx queue.
webidl_cb!(fn cb_os_ix_exec_step(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let op = idx_i32(scope, ctx, 0).unwrap_or(-1);
    let srec = idx_obj(scope, ctx, 1)?;
    let nv = ctx.get_index(scope, 2)?;
    let exec_ixs = prop_map(scope, srec, "execIndexes")?;
    if op == 1 {
        let _ = exec_ixs.delete(scope, nv);
        rv.set_undefined();
        return None;
    }
    let irec = idx_obj(scope, ctx, 3)?;
    let global = scope.get_current_context().global(scope);
    if prop_bool(scope, irec, "unique") {
        if let Some(data) = prop_map(scope, srec, "data") {
            let d_arr = data.as_array(scope);
            let mut seen = std::collections::HashSet::new();
            let mut j = 0u32;
            while j + 1 < d_arr.length() {
                if let Some(row) = idx_obj(scope, d_arr, j + 1) {
                    let val = get_prop(scope, row, "value")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    for k in idb_idx_keys(scope, global, irec, val) {
                        if !seen.insert(idb_enc(scope, k)) {
                            let iname = nv.to_rust_string_lossy(scope);
                            let err = idb_err(
                                scope,
                                global,
                                "ConstraintError",
                                &format!(
                                    "Unable to add key to index '{iname}': at least one key does not satisfy the uniqueness requirements."
                                ),
                            );
                            rv.set(err);
                            return None;
                        }
                    }
                }
                j += 2;
            }
        }
    }
    let _ = exec_ixs.set(scope, nv, irec.into());
    rv.set_undefined();
});

webidl_cb!(fn cb_os_create_index(scope, args, mut rv) {
    if !idb_argc(scope, args.length(), 2, "createIndex", "IDBObjectStore") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_OS, args.this().into()) else {
        return;
    };
    let Some(tx) = prop_obj(scope, s, "tx") else {
        return;
    };
    let Some(t) = idb_get_obj(scope, WM_TX, tx.into()) else {
        return;
    };
    if !get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "versionchange")
    {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "createIndex",
            "IDBObjectStore",
            "The database is not running a version change transaction.",
        );
        return;
    }
    if prop_bool(scope, s, "deleted") {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "createIndex",
            "IDBObjectStore",
            "The object store has been deleted.",
        );
        return;
    }
    if prop_bool(scope, t, "done")
        || prop_bool(scope, t, "aborted")
        || prop_bool(scope, t, "committing")
        || !prop_bool(scope, t, "active")
    {
        throw_idb_ex(
            scope,
            global,
            "TransactionInactiveError",
            "createIndex",
            "IDBObjectStore",
            "The transaction is not active.",
        );
        return;
    }
    let Some(nv) = js_to_v8_string(scope, args.get(0)) else {
        return;
    };
    let raw_kp = args.get(1);
    let sym_it = v8::Symbol::get_iterator(scope);
    let is_iter = as_obj(raw_kp)
        .and_then(|o| o.get(scope, sym_it.into()))
        .is_some_and(|v| v.is_function());
    let kp: Local<v8::Value> = if raw_kp.is_string() {
        raw_kp
    } else if raw_kp.is_array() || is_iter {
        let Some(items) = crate::webidl::core::convert::sequence(
            scope,
            raw_kp,
            "Failed to execute 'createIndex' on 'IDBObjectStore'",
        ) else {
            return;
        };
        let out = v8::Array::new(scope, items.len() as i32);
        for (i, el) in items.into_iter().enumerate() {
            let mut cyc = Vec::new();
            if has_array_cycle(scope, el, &mut cyc) {
                let msg = v8_str(scope, "Maximum call stack size exceeded");
                let err = v8::Exception::range_error(scope, msg);
                scope.throw_exception(err);
                return;
            }
            let Some(es) = js_to_string(scope, el) else {
                return;
            };
            let ev = v8_str(scope, &es);
            out.set_index(scope, i as u32, ev.into());
        }
        out.into()
    } else {
        let Some(ks) = js_to_string(scope, raw_kp) else {
            return;
        };
        v8_str(scope, &ks).into()
    };
    let raw_opts = args.get(2);
    let (multi, unique) = if raw_opts.is_null_or_undefined() {
        (false, false)
    } else {
        let Some(oo) = as_obj(raw_opts) else {
            crate::webidl::core::convert::fail(
                scope,
                "parameter 3 ('options') is not an object.",
                Some("Failed to execute 'createIndex' on 'IDBObjectStore'"),
            );
            return;
        };
        let Some(mv) = get_prop(scope, oo, "multiEntry") else {
            return;
        };
        let Some(uv) = get_prop(scope, oo, "unique") else {
            return;
        };
        (mv.boolean_value(scope), uv.boolean_value(scope))
    };
    let Some(ixs) = prop_obj(scope, s, "srec")
        .and_then(|sr| get_prop(scope, sr, "indexes"))
        .and_then(as_map)
    else {
        return;
    };
    if ixs.has(scope, nv.into()).unwrap_or(false) {
        throw_idb_ex(
            scope,
            global,
            "ConstraintError",
            "createIndex",
            "IDBObjectStore",
            "An index with the specified name already exists.",
        );
        return;
    }
    if !idb_valid_path(scope, global, kp) {
        throw_idb_ex(
            scope,
            global,
            "SyntaxError",
            "createIndex",
            "IDBObjectStore",
            "The keyPath argument contains an invalid key path.",
        );
        return;
    }
    if kp.is_array() && multi {
        throw_idb_ex(
            scope,
            global,
            "InvalidAccessError",
            "createIndex",
            "IDBObjectStore",
            "The keyPath argument was an array and the multiEntry option is true.",
        );
        return;
    }
    let Some(srec) = prop_obj(scope, s, "srec") else {
        return;
    };
    let irec = v8::Object::new(scope);
    set_prop(scope, irec, "name", nv.into());
    set_prop(scope, irec, "keyPath", kp);
    set_prop_bool(scope, irec, "unique", unique);
    set_prop_bool(scope, irec, "multiEntry", multi);
    let _ = ixs.set(scope, nv.into(), irec.into());

    let inst_opt = idb_index_inst(scope, global, args.this(), irec);
    let ix_bag = inst_opt.and_then(|inst| idb_get_obj(scope, WM_IX, inst.into()));
    if let Some(bag) = ix_bag {
        set_prop_bool(scope, bag, "createdInTx", true);
    }

    let uctx = v8::Array::new(scope, 5);
    uctx.set_index(scope, 0, ixs.into());
    uctx.set_index(scope, 1, nv.into());
    let undef_v: Local<v8::Value> = v8::undefined(scope).into();
    uctx.set_index(scope, 2, undef_v);
    if let Some(bag) = ix_bag {
        uctx.set_index(scope, 3, bag.into());
    }
    if let Some(ex) = prop_map(scope, srec, "execIndexes") {
        uctx.set_index(scope, 4, ex.into());
    }
    if let (Some(undo), Some(uf)) = (
        prop_arr(scope, t, "undo"),
        v8::Function::builder_raw(cb_os_ix_undo)
            .data(uctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) {
        undo.set_index(scope, undo.length(), uf.into());
    }
    // Queue index population & uniqueness validation in FIFO order on `tx`.
    let ectx = v8::Array::new(scope, 4);
    ectx.set_index(scope, 0, v8::Integer::new(scope, 0).into());
    ectx.set_index(scope, 1, srec.into());
    ectx.set_index(scope, 2, nv.into());
    ectx.set_index(scope, 3, irec.into());
    if let Some(ef) = v8::Function::builder_raw(cb_os_ix_exec_step)
        .data(ectx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        idb_queue_internal(scope, global, tx, ef);
    }
    if let Some(inst) = inst_opt {
        rv.set(inst.into());
    }
});

webidl_cb!(fn cb_os_delete_index(scope, args) {
    if !idb_argc(scope, args.length(), 1, "deleteIndex", "IDBObjectStore") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_OS, args.this().into()) else {
        return;
    };
    let Some(tx) = prop_obj(scope, s, "tx") else {
        return;
    };
    let Some(t) = idb_get_obj(scope, WM_TX, tx.into()) else {
        return;
    };
    if !get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "versionchange")
    {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "deleteIndex",
            "IDBObjectStore",
            "The database is not running a version change transaction.",
        );
        return;
    }
    if prop_bool(scope, s, "deleted") {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "deleteIndex",
            "IDBObjectStore",
            "The object store has been deleted.",
        );
        return;
    }
    if prop_bool(scope, t, "done")
        || prop_bool(scope, t, "aborted")
        || prop_bool(scope, t, "committing")
        || !prop_bool(scope, t, "active")
    {
        throw_idb_ex(
            scope,
            global,
            "TransactionInactiveError",
            "deleteIndex",
            "IDBObjectStore",
            "The transaction is not active.",
        );
        return;
    }
    let Some(nv) = js_to_v8_string(scope, args.get(0)) else {
        return;
    };
    let Some(srec) = prop_obj(scope, s, "srec") else {
        return;
    };
    let Some(ixs) = get_prop(scope, srec, "indexes").and_then(as_map) else {
        return;
    };
    let Some(irec) = ixs.get(scope, nv.into()).filter(|v| !v.is_undefined()) else {
        throw_idb_ex(
            scope,
            global,
            "NotFoundError",
            "deleteIndex",
            "IDBObjectStore",
            "The specified index was not found.",
        );
        return;
    };
    let _ = ixs.delete(scope, nv.into());
    let ix_bag = prop_map(scope, s, "ixs")
        .and_then(|m| m.get(scope, irec))
        .filter(|v| !v.is_undefined())
        .and_then(|inst| idb_get_obj(scope, WM_IX, inst));
    if let Some(bag) = ix_bag {
        set_prop_bool(scope, bag, "deleted", true);
    }
    let uctx = v8::Array::new(scope, 5);
    uctx.set_index(scope, 0, ixs.into());
    uctx.set_index(scope, 1, nv.into());
    uctx.set_index(scope, 2, irec);
    if let Some(bag) = ix_bag {
        uctx.set_index(scope, 3, bag.into());
    }
    if let Some(ex) = prop_map(scope, srec, "execIndexes") {
        uctx.set_index(scope, 4, ex.into());
    }
    if let (Some(undo), Some(uf)) = (
        prop_arr(scope, t, "undo"),
        v8::Function::builder_raw(cb_os_ix_undo)
            .data(uctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) {
        undo.set_index(scope, undo.length(), uf.into());
    }
    let ectx = v8::Array::new(scope, 3);
    ectx.set_index(scope, 0, v8::Integer::new(scope, 1).into());
    ectx.set_index(scope, 1, srec.into());
    ectx.set_index(scope, 2, nv.into());
    if let Some(ef) = v8::Function::builder_raw(cb_os_ix_exec_step)
        .data(ectx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        idb_queue_internal(scope, global, tx, ef);
    }
});

pub(crate) fn install_idb_store(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let sym = v8::Symbol::get_to_string_tag(scope);
    // IDBObjectStore
    if let Some((os_ctor, os_p)) = build_iface(
        scope,
        global,
        "IDBObjectStore",
        0,
        cb_idb_illegal_ctor,
        None,
    ) {
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_os_name_get, "get name", 0, None),
            make_native_fn(scope, cb_os_name_set, "set name", 1, None),
        ) {
            def_acc_on(scope, global, os_p, "name", gf, Some(sf));
        }
        for (prop, cb) in [
            ("keyPath", cb_os_key_path as RawCb),
            ("indexNames", cb_os_index_names as RawCb),
            ("transaction", cb_os_tx as RawCb),
            ("autoIncrement", cb_os_auto_inc as RawCb),
        ] {
            let gname = format!("get {prop}");
            if let Some(gf) = make_native_fn(scope, cb, &gname, 0, None) {
                def_acc_on(scope, global, os_p, prop, gf, None);
            }
        }
        for (mname, mlen, mcb, tag) in [
            ("put", 1, cb_os_put_or_add as RawCb, Some(0)),
            ("add", 1, cb_os_put_or_add as RawCb, Some(1)),
            ("get", 1, cb_os_get_or_key as RawCb, Some(1)),
            ("getKey", 1, cb_os_get_or_key as RawCb, Some(2)),
            ("getAll", 0, cb_os_get_all_kind as RawCb, Some(3)),
            ("getAllKeys", 0, cb_os_get_all_kind as RawCb, Some(4)),
            ("getAllRecords", 0, cb_os_get_all_kind as RawCb, Some(5)),
            ("count", 0, cb_os_count as RawCb, None),
            ("delete", 1, cb_os_delete as RawCb, None),
            ("clear", 0, cb_os_clear as RawCb, None),
            ("openCursor", 0, cb_os_open_cursor_kind as RawCb, Some(0)),
            ("openKeyCursor", 0, cb_os_open_cursor_kind as RawCb, Some(1)),
            ("index", 1, cb_os_index as RawCb, None),
            ("createIndex", 2, cb_os_create_index as RawCb, None),
            ("deleteIndex", 1, cb_os_delete_index as RawCb, None),
        ] {
            let dv = tag.map(|t| v8::Integer::new(scope, t).into());
            def_pub_method(scope, os_p, mname, mlen, mcb, dv);
        }
        let tv = v8_str(scope, "IDBObjectStore");
        let _ = os_p.define_own_property(
            scope,
            sym.into(),
            tv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        seal_iface(scope, os_ctor, os_p);
    }
}
