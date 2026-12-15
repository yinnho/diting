//! Phase D1p: Native `IDBObjectStore`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, wm_get, RawCb};
use super::idb_cursor_d1p::{
    idb_check_unique, idb_list, idb_open_cursor, idb_query_args, idb_rows,
};
use super::idb_keys_d1p::{
    cb_idb_illegal_ctor, def_pub_method, idb_argc, idb_brand, idb_can_inject, idb_clone_key,
    idb_enc, idb_enum, idb_extract_checked, idb_inject, idb_str_list, idb_valid_key_checked,
    idb_valid_path, idb_wm, js_to_string, js_to_v8_string, throw_idb_err, throw_idb_ex, IDB_DIRS,
    IDB_KEYERR, WM_IX, WM_OS, WM_TX,
};
use super::idb_range_d1p::{has_array_cycle, idb_clone, idb_in_range, idb_mk_record, idb_to_range};
use super::idb_tx_d1p::{idb_index_inst, idb_new_req, idb_queue, idb_snap, push_meta_undo};
use super::value_families::{build_iface, seal_iface};

pub(crate) fn idb_store_external_refs() -> [RawCb; 23] {
    [
        cb_os_name_get,
        cb_os_name_set,
        cb_os_key_path,
        cb_os_index_names,
        cb_os_tx,
        cb_os_auto_inc,
        cb_os_put,
        cb_os_add,
        cb_os_get,
        cb_os_get_key,
        cb_os_get_all,
        cb_os_get_all_keys,
        cb_os_get_all_records,
        cb_os_count,
        cb_os_delete,
        cb_os_clear,
        cb_os_open_cursor,
        cb_os_open_key_cursor,
        cb_os_index,
        cb_os_create_index,
        cb_os_delete_index,
        cb_os_ix_undo,
        cb_os_prod_dispatch,
    ]
}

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
    let tx = get_prop(scope, s, "tx").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let t = idb_wm(scope, global, WM_TX)
        .and_then(|wm| wm_get(scope, wm, tx.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if get_prop(scope, s, "deleted").is_some_and(|v| v.boolean_value(scope)) {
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
    if get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "aborted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "committing").is_some_and(|v| v.boolean_value(scope))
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
    let srec = get_prop(scope, s, "srec").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    Some((s, t, srec))
}

unsafe extern "C" fn cb_os_name_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_OS, args.this().into()) else {
        return;
    };
    if let Some(nm) = get_prop(scope, s, "name").or_else(|| {
        get_prop(scope, s, "srec")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|sr| get_prop(scope, sr, "name"))
    }) {
        rv.set(nm);
    }
}

unsafe extern "C" fn cb_os_name_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_OS, args.this().into()) else {
        return;
    };
    let (Some(tx), Some(srec)) = (
        get_prop(scope, s, "tx"),
        get_prop(scope, s, "srec").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(t) = idb_wm(scope, global, WM_TX)
        .and_then(|wm| wm_get(scope, wm, tx))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if !get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "versionchange")
    {
        throw_idb_err(
            scope,
            global,
            "InvalidStateError",
            "Failed to set the 'name' property on 'IDBObjectStore': The database is not running a version change transaction.",
        );
        return;
    }
    if get_prop(scope, s, "deleted").is_some_and(|v| v.boolean_value(scope)) {
        throw_idb_err(
            scope,
            global,
            "InvalidStateError",
            "Failed to set the 'name' property on 'IDBObjectStore': The object store has been deleted.",
        );
        return;
    }
    if get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "aborted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "committing").is_some_and(|v| v.boolean_value(scope))
    {
        throw_idb_err(
            scope,
            global,
            "TransactionInactiveError",
            "Failed to set the 'name' property on 'IDBObjectStore': The transaction is not active.",
        );
        return;
    }
    let Some(nv) = js_to_v8_string(scope, args.get(0)) else {
        return;
    };
    let cur_k = get_prop(scope, srec, "name").unwrap_or_else(|| v8_str(scope, "").into());
    if cur_k.strict_equals(nv.into()) {
        return;
    }
    let Some(stores) = get_prop(scope, t, "rec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|r| get_prop(scope, r, "stores"))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    if stores.has(scope, nv.into()).unwrap_or(false) {
        throw_idb_err(
            scope,
            global,
            "ConstraintError",
            "Failed to set the 'name' property on 'IDBObjectStore': An object store with the specified name already exists.",
        );
        return;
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
    if let Some(sc) = get_prop(scope, t, "scope").and_then(|v| Local::<v8::Set>::try_from(v).ok()) {
        let _ = sc.delete(scope, cur_k);
        let _ = sc.add(scope, nv.into());
    }
}

unsafe extern "C" fn cb_os_key_path(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_OS, args.this().into()) else {
        return;
    };
    if let Some(kp) = get_prop(scope, s, "keyPath").or_else(|| {
        get_prop(scope, s, "srec")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|sr| get_prop(scope, sr, "keyPath"))
    }) {
        rv.set(kp);
    }
}

unsafe extern "C" fn cb_os_index_names(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if idb_brand(scope, global, WM_OS, args.this().into()).is_none() {
        return;
    }
    if let Some(sl) = idb_str_list(scope, global, 2, args.this().into()) {
        rv.set(sl);
    }
}

unsafe extern "C" fn cb_os_tx(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_OS, args.this().into()) else {
        return;
    };
    if let Some(tx) = get_prop(scope, s, "tx") {
        rv.set(tx);
    }
}

unsafe extern "C" fn cb_os_auto_inc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_OS, args.this().into()) else {
        return;
    };
    let ai = get_prop(scope, s, "srec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|sr| get_prop(scope, sr, "autoIncrement"))
        .is_some_and(|v| v.boolean_value(scope));
    rv.set_bool(ai);
}

// Producer dispatcher for async `IDBObjectStore` request settlement:
// op 0: put/add, 1: get, 2: getKey, 3: getAll, 4: getAllKeys, 5: getAllRecords,
// 6: count, 7: delete, 8: clear
unsafe extern "C" fn cb_os_prod_dispatch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let op = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(srec) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    match op {
        0 => {
            // [0, srec, t, clone, explicit, noOverwrite]
            let (Some(t), Some(clone), Some(explicit)) = (
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 3),
                ctx.get_index(scope, 4),
            ) else {
                return;
            };
            let no_overwrite = ctx
                .get_index(scope, 5)
                .is_some_and(|v| v.boolean_value(scope));
            let ai = get_prop(scope, srec, "autoIncrement").is_some_and(|v| v.boolean_value(scope));
            let prev_seq = get_prop(scope, srec, "seq")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let k: Local<v8::Value> = if !explicit.is_undefined() {
                let ck = idb_clone_key(scope, explicit);
                if ck.is_number() && ai {
                    let nf = ck.number_value(scope).unwrap_or(0.0).floor();
                    if nf > prev_seq {
                        idb_snap(scope, t, srec);
                        let new_seq = nf.min(9007199254740992.0);
                        let sv = v8::Number::new(scope, new_seq);
                        set_prop(scope, srec, "seq", sv.into());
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
                    return;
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
            let Some(data) =
                get_prop(scope, srec, "data").and_then(|v| Local::<v8::Map>::try_from(v).ok())
            else {
                return;
            };
            let es = v8_str(scope, &enc);
            if no_overwrite && data.has(scope, es.into()).unwrap_or(false) {
                let psv = v8::Number::new(scope, prev_seq);
                set_prop(scope, srec, "seq", psv.into());
                throw_idb_err(
                    scope,
                    global,
                    "ConstraintError",
                    "Key already exists in the object store.",
                );
                return;
            }
            if let Some(msg) = idb_check_unique(scope, global, srec, clone, &enc) {
                let psv = v8::Number::new(scope, prev_seq);
                set_prop(scope, srec, "seq", psv.into());
                throw_idb_err(scope, global, "ConstraintError", &msg);
                return;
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
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
                    return;
                }
            }
            rv.set_undefined();
        }
        3..=5 => {
            // [3/4/5, srec, range, n, dir]
            let range = ctx
                .get_index(scope, 2)
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let n = ctx
                .get_index(scope, 3)
                .and_then(|v| v.number_value(scope))
                .map(|x| {
                    if x.is_infinite() {
                        usize::MAX
                    } else {
                        x as usize
                    }
                })
                .unwrap_or(usize::MAX);
            let dir = ctx
                .get_index(scope, 4)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "next".to_string());
            let raw_rows = idb_rows(scope, srec);
            let rows = idb_list(scope, global, raw_rows, range, &dir);
            let take_n = rows.len().min(n);
            let out = v8::Array::new(scope, take_n as i32);
            for (i, r) in rows.into_iter().take(take_n).enumerate() {
                let rk = get_prop(scope, r, "key").unwrap_or_else(|| v8::undefined(scope).into());
                let val =
                    get_prop(scope, r, "value").unwrap_or_else(|| v8::undefined(scope).into());
                let elem: Local<v8::Value> = if op == 3 {
                    let Some(cl) = idb_clone(scope, global, val, "getAll", "IDBObjectStore") else {
                        return;
                    };
                    cl
                } else if op == 4 {
                    idb_clone_key(scope, rk)
                } else {
                    let ck1 = idb_clone_key(scope, rk);
                    let ck2 = idb_clone_key(scope, rk);
                    let Some(cl) = idb_clone(scope, global, val, "getAllRecords", "IDBObjectStore")
                    else {
                        return;
                    };
                    let Some(rec) = idb_mk_record(scope, global, ck1, ck2, cl) else {
                        return;
                    };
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
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
                get_prop(scope, srec, "data")
                    .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                    .map(|m| m.size())
                    .unwrap_or(0)
            };
            rv.set(v8::Integer::new_from_unsigned(scope, cnt as u32).into());
        }
        7 => {
            // [7, srec, t, range]
            let Some(t) = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let range = ctx
                .get_index(scope, 3)
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            idb_snap(scope, t, srec);
            if let Some(data) =
                get_prop(scope, srec, "data").and_then(|v| Local::<v8::Map>::try_from(v).ok())
            {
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
            let Some(t) = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            idb_snap(scope, t, srec);
            if let Some(data) =
                get_prop(scope, srec, "data").and_then(|v| Local::<v8::Map>::try_from(v).ok())
            {
                data.clear();
            }
            rv.set_undefined();
        }
        _ => {}
    }
}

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

fn idb_put_impl(info: *const FunctionCallbackInfo, meth: &str, no_overwrite: bool) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !idb_argc(scope, args.length(), 1, meth, "IDBObjectStore") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some((s, t, srec)) = idb_os(scope, global, args.this().into(), meth) else {
        return;
    };
    if get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "readonly") {
        throw_idb_ex(
            scope,
            global,
            "ReadOnlyError",
            meth,
            "IDBObjectStore",
            "The transaction is read-only.",
        );
        return;
    }
    let Some(clone) = idb_clone(scope, global, args.get(0), meth, "IDBObjectStore") else {
        return;
    };
    let key = args.get(1);
    let kp = get_prop(scope, srec, "keyPath").unwrap_or_else(|| v8::null(scope).into());
    let ai = get_prop(scope, srec, "autoIncrement").is_some_and(|v| v.boolean_value(scope));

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
            return;
        }
        let Ok(extracted) = idb_extract_checked(scope, global, kp, clone) else {
            return;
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
                    return;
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
                    return;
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
                        return;
                    }
                    Err(()) => return,
                }
                explicit = kv;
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
                return;
            }
            Err(()) => return,
        }
        explicit = key;
    } else if !ai {
        throw_idb_ex(
            scope,
            global,
            "DataError",
            meth,
            "IDBObjectStore",
            "The object store uses out-of-line keys and has no key generator and the key parameter was not provided.",
        );
        return;
    }

    let Some(tx) = get_prop(scope, s, "tx").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ctx = v8::Array::new(scope, 6);
    ctx.set_index(scope, 0, v8::Integer::new(scope, 0).into());
    ctx.set_index(scope, 1, srec.into());
    ctx.set_index(scope, 2, t.into());
    ctx.set_index(scope, 3, clone);
    ctx.set_index(scope, 4, explicit);
    ctx.set_index(scope, 5, v8::Boolean::new(scope, no_overwrite).into());
    os_queue_op(scope, global, args.this(), tx, ctx, &mut rv);
}

unsafe extern "C" fn cb_os_put(info: *const FunctionCallbackInfo) {
    idb_put_impl(info, "put", false);
}
unsafe extern "C" fn cb_os_add(info: *const FunctionCallbackInfo) {
    idb_put_impl(info, "add", true);
}

fn idb_os_get_impl(info: *const FunctionCallbackInfo, meth: &str, op: i32) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !idb_argc(scope, args.length(), 1, meth, "IDBObjectStore") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some((s, _, srec)) = idb_os(scope, global, args.this().into(), meth) else {
        return;
    };
    let Ok(range) = idb_to_range(scope, global, args.get(0), meth, "IDBObjectStore", true) else {
        return;
    };
    let Some(tx) = get_prop(scope, s, "tx").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ctx = v8::Array::new(scope, 3);
    ctx.set_index(scope, 0, v8::Integer::new(scope, op).into());
    ctx.set_index(scope, 1, srec.into());
    let rv_v: Local<v8::Value> = range
        .map(|r| r.into())
        .unwrap_or_else(|| v8::null(scope).into());
    ctx.set_index(scope, 2, rv_v);
    os_queue_op(scope, global, args.this(), tx, ctx, &mut rv);
}

unsafe extern "C" fn cb_os_get(info: *const FunctionCallbackInfo) {
    idb_os_get_impl(info, "get", 1);
}
unsafe extern "C" fn cb_os_get_key(info: *const FunctionCallbackInfo) {
    idb_os_get_impl(info, "getKey", 2);
}

fn idb_os_all_impl(info: *const FunctionCallbackInfo, meth: &str, op: i32, records_mode: bool) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((s, _, srec)) = idb_os(scope, global, args.this().into(), meth) else {
        return;
    };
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
    let Some((range, n, dir)) = idb_query_args(scope, global, a0, a1, meth, "IDBObjectStore")
    else {
        return;
    };
    let Some(tx) = get_prop(scope, s, "tx").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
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
}

unsafe extern "C" fn cb_os_get_all(info: *const FunctionCallbackInfo) {
    idb_os_all_impl(info, "getAll", 3, false);
}
unsafe extern "C" fn cb_os_get_all_keys(info: *const FunctionCallbackInfo) {
    idb_os_all_impl(info, "getAllKeys", 4, false);
}
unsafe extern "C" fn cb_os_get_all_records(info: *const FunctionCallbackInfo) {
    idb_os_all_impl(info, "getAllRecords", 5, true);
}

unsafe extern "C" fn cb_os_count(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((s, _, srec)) = idb_os(scope, global, args.this().into(), "count") else {
        return;
    };
    let Ok(range) = idb_to_range(scope, global, args.get(0), "count", "IDBObjectStore", false)
    else {
        return;
    };
    let Some(tx) = get_prop(scope, s, "tx").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ctx = v8::Array::new(scope, 3);
    ctx.set_index(scope, 0, v8::Integer::new(scope, 6).into());
    ctx.set_index(scope, 1, srec.into());
    let rv_v: Local<v8::Value> = range
        .map(|r| r.into())
        .unwrap_or_else(|| v8::null(scope).into());
    ctx.set_index(scope, 2, rv_v);
    os_queue_op(scope, global, args.this(), tx, ctx, &mut rv);
}

unsafe extern "C" fn cb_os_delete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !idb_argc(scope, args.length(), 1, "delete", "IDBObjectStore") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some((s, t, srec)) = idb_os(scope, global, args.this().into(), "delete") else {
        return;
    };
    if get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "readonly") {
        throw_idb_ex(
            scope,
            global,
            "ReadOnlyError",
            "delete",
            "IDBObjectStore",
            "The transaction is read-only.",
        );
        return;
    }
    let Ok(range) = idb_to_range(scope, global, args.get(0), "delete", "IDBObjectStore", true)
    else {
        return;
    };
    let Some(tx) = get_prop(scope, s, "tx").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ctx = v8::Array::new(scope, 4);
    ctx.set_index(scope, 0, v8::Integer::new(scope, 7).into());
    ctx.set_index(scope, 1, srec.into());
    ctx.set_index(scope, 2, t.into());
    let rv_v: Local<v8::Value> = range
        .map(|r| r.into())
        .unwrap_or_else(|| v8::null(scope).into());
    ctx.set_index(scope, 3, rv_v);
    os_queue_op(scope, global, args.this(), tx, ctx, &mut rv);
}

unsafe extern "C" fn cb_os_clear(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((s, t, srec)) = idb_os(scope, global, args.this().into(), "clear") else {
        return;
    };
    if get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "readonly") {
        throw_idb_ex(
            scope,
            global,
            "ReadOnlyError",
            "clear",
            "IDBObjectStore",
            "The transaction is read-only.",
        );
        return;
    }
    let Some(tx) = get_prop(scope, s, "tx").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ctx = v8::Array::new(scope, 3);
    ctx.set_index(scope, 0, v8::Integer::new(scope, 8).into());
    ctx.set_index(scope, 1, srec.into());
    ctx.set_index(scope, 2, t.into());
    os_queue_op(scope, global, args.this(), tx, ctx, &mut rv);
}

fn idb_os_cursor_impl(info: *const FunctionCallbackInfo, meth: &str, key_only: bool) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((s, _, srec)) = idb_os(scope, global, args.this().into(), meth) else {
        return;
    };
    let Ok(range) = idb_to_range(scope, global, args.get(0), meth, "IDBObjectStore", false) else {
        return;
    };
    let dir = if args.get(1).is_undefined() {
        "next".to_string()
    } else {
        let ctx = format!("Failed to execute '{meth}' on 'IDBObjectStore': ");
        let Some(d) = idb_enum(scope, args.get(1), &IDB_DIRS, "IDBCursorDirection", &ctx) else {
            return;
        };
        d
    };
    let Some(tx) = get_prop(scope, s, "tx").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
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
}

unsafe extern "C" fn cb_os_open_cursor(info: *const FunctionCallbackInfo) {
    idb_os_cursor_impl(info, "openCursor", false);
}
unsafe extern "C" fn cb_os_open_key_cursor(info: *const FunctionCallbackInfo) {
    idb_os_cursor_impl(info, "openKeyCursor", true);
}

unsafe extern "C" fn cb_os_index(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !idb_argc(scope, args.length(), 1, "index", "IDBObjectStore") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_OS, args.this().into()) else {
        return;
    };
    if get_prop(scope, s, "deleted").is_some_and(|v| v.boolean_value(scope)) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "index",
            "IDBObjectStore",
            "The object store has been deleted.",
        );
        return;
    }
    let tx_done = get_prop(scope, s, "tx")
        .and_then(|tx| idb_wm(scope, global, WM_TX).and_then(|wm| wm_get(scope, wm, tx)))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|t| {
            get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope))
                || get_prop(scope, t, "aborted").is_some_and(|v| v.boolean_value(scope))
                || get_prop(scope, t, "committing").is_some_and(|v| v.boolean_value(scope))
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
        return;
    }
    let Some(nv) = js_to_v8_string(scope, args.get(0)) else {
        return;
    };
    let irec_opt = get_prop(scope, s, "srec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|sr| get_prop(scope, sr, "indexes"))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .and_then(|m| m.get(scope, nv.into()))
        .filter(|v| !v.is_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let Some(irec) = irec_opt else {
        throw_idb_ex(
            scope,
            global,
            "NotFoundError",
            "index",
            "IDBObjectStore",
            "The specified index was not found.",
        );
        return;
    };
    if let Some(inst) = idb_index_inst(scope, global, args.this(), irec) {
        rv.set(inst.into());
    }
}

unsafe extern "C" fn cb_os_ix_undo(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(ixs), Some(nv)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        ctx.get_index(scope, 1),
    ) else {
        return;
    };
    let ix_bag = ctx
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(irec) = ctx.get_index(scope, 2).filter(|v| !v.is_undefined()) {
        // Undo deleteIndex: restore in map & un-delete unless created in this tx
        let _ = ixs.set(scope, nv, irec);
        if let Some(bag) = ix_bag {
            if !get_prop(scope, bag, "createdInTx").is_some_and(|v| v.boolean_value(scope)) {
                let fls = v8::Boolean::new(scope, false);
                set_prop(scope, bag, "deleted", fls.into());
            }
        }
    } else {
        // Undo createIndex: remove from map & mark index handle deleted
        let _ = ixs.delete(scope, nv);
        if let Some(bag) = ix_bag {
            let tru = v8::Boolean::new(scope, true);
            set_prop(scope, bag, "deleted", tru.into());
        }
    }
}

unsafe extern "C" fn cb_os_create_index(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !idb_argc(scope, args.length(), 2, "createIndex", "IDBObjectStore") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_OS, args.this().into()) else {
        return;
    };
    let Some(t) = get_prop(scope, s, "tx")
        .and_then(|tx| idb_wm(scope, global, WM_TX).and_then(|wm| wm_get(scope, wm, tx)))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if !get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "versionchange")
        || get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope))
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
    if get_prop(scope, s, "deleted").is_some_and(|v| v.boolean_value(scope)) {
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
    let Some(nv) = js_to_v8_string(scope, args.get(0)) else {
        return;
    };
    let raw_kp = args.get(1);
    let sym_it = v8::Symbol::get_iterator(scope);
    let is_iter = Local::<v8::Object>::try_from(raw_kp)
        .ok()
        .and_then(|o| o.get(scope, sym_it.into()))
        .is_some_and(|v| v.is_function());
    let kp: Local<v8::Value> = if raw_kp.is_string() {
        raw_kp
    } else if raw_kp.is_array() || is_iter {
        let Some(items) = super::convert::sequence(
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
        let Ok(oo) = Local::<v8::Object>::try_from(raw_opts) else {
            super::convert::fail(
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
    let Some(ixs) = get_prop(scope, s, "srec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|sr| get_prop(scope, sr, "indexes"))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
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
    let irec = v8::Object::new(scope);
    set_prop(scope, irec, "name", nv.into());
    set_prop(scope, irec, "keyPath", kp);
    let uq_v = v8::Boolean::new(scope, unique);
    set_prop(scope, irec, "unique", uq_v.into());
    let me_v = v8::Boolean::new(scope, multi);
    set_prop(scope, irec, "multiEntry", me_v.into());
    let _ = ixs.set(scope, nv.into(), irec.into());

    let inst_opt = idb_index_inst(scope, global, args.this(), irec);
    let ix_bag = inst_opt
        .and_then(|inst| idb_wm(scope, global, WM_IX).and_then(|wm| wm_get(scope, wm, inst.into())))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(bag) = ix_bag {
        let tru = v8::Boolean::new(scope, true);
        set_prop(scope, bag, "createdInTx", tru.into());
    }

    let uctx = v8::Array::new(scope, 4);
    uctx.set_index(scope, 0, ixs.into());
    uctx.set_index(scope, 1, nv.into());
    let undef_v: Local<v8::Value> = v8::undefined(scope).into();
    uctx.set_index(scope, 2, undef_v);
    if let Some(bag) = ix_bag {
        uctx.set_index(scope, 3, bag.into());
    }
    if let (Some(undo), Some(uf)) = (
        get_prop(scope, t, "undo").and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        v8::Function::builder_raw(cb_os_ix_undo)
            .data(uctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) {
        undo.set_index(scope, undo.length(), uf.into());
    }
    if let Some(inst) = inst_opt {
        rv.set(inst.into());
    }
}

unsafe extern "C" fn cb_os_delete_index(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !idb_argc(scope, args.length(), 1, "deleteIndex", "IDBObjectStore") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(s) = idb_brand(scope, global, WM_OS, args.this().into()) else {
        return;
    };
    let Some(t) = get_prop(scope, s, "tx")
        .and_then(|tx| idb_wm(scope, global, WM_TX).and_then(|wm| wm_get(scope, wm, tx)))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
    if get_prop(scope, s, "deleted").is_some_and(|v| v.boolean_value(scope)) {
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
    if get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "aborted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "committing").is_some_and(|v| v.boolean_value(scope))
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
    let Some(ixs) = get_prop(scope, s, "srec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|sr| get_prop(scope, sr, "indexes"))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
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
    let ix_bag = get_prop(scope, s, "ixs")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .and_then(|m| m.get(scope, irec))
        .filter(|v| !v.is_undefined())
        .and_then(|inst| idb_wm(scope, global, WM_IX).and_then(|wm| wm_get(scope, wm, inst)))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(bag) = ix_bag {
        let tru = v8::Boolean::new(scope, true);
        set_prop(scope, bag, "deleted", tru.into());
    }
    let uctx = v8::Array::new(scope, 4);
    uctx.set_index(scope, 0, ixs.into());
    uctx.set_index(scope, 1, nv.into());
    uctx.set_index(scope, 2, irec);
    if let Some(bag) = ix_bag {
        uctx.set_index(scope, 3, bag.into());
    }
    if let (Some(undo), Some(uf)) = (
        get_prop(scope, t, "undo").and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        v8::Function::builder_raw(cb_os_ix_undo)
            .data(uctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) {
        undo.set_index(scope, undo.length(), uf.into());
    }
}

pub(super) fn install_idb_store(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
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
        for (mname, mlen, mcb) in [
            ("put", 1, cb_os_put as RawCb),
            ("add", 1, cb_os_add as RawCb),
            ("get", 1, cb_os_get as RawCb),
            ("getKey", 1, cb_os_get_key as RawCb),
            ("getAll", 0, cb_os_get_all as RawCb),
            ("getAllKeys", 0, cb_os_get_all_keys as RawCb),
            ("getAllRecords", 0, cb_os_get_all_records as RawCb),
            ("count", 0, cb_os_count as RawCb),
            ("delete", 1, cb_os_delete as RawCb),
            ("clear", 0, cb_os_clear as RawCb),
            ("openCursor", 0, cb_os_open_cursor as RawCb),
            ("openKeyCursor", 0, cb_os_open_key_cursor as RawCb),
            ("index", 1, cb_os_index as RawCb),
            ("createIndex", 2, cb_os_create_index as RawCb),
            ("deleteIndex", 1, cb_os_delete_index as RawCb),
        ] {
            def_pub_method(scope, os_p, mname, mlen, mcb, None);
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
