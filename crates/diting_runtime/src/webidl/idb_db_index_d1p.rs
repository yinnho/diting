//! Phase D1p: Native `IDBDatabase` and `IDBIndex`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, wm_get, RawCb};
use super::idb_cursor_d1p::{idb_idx_rows, idb_list, idb_open_cursor, idb_query_args};
use super::idb_keys_d1p::{
    cb_idb_illegal_ctor, def_pub_method, idb_argc, idb_brand, idb_clone_key, idb_enum,
    idb_str_list, idb_valid_path, idb_wm, inherit_iface, install_idb_handlers, js_to_string,
    js_to_v8_string, throw_idb_err, throw_idb_ex, throw_type_err, IDB_DIRS, WM_DB, WM_IX, WM_OS,
    WM_TX,
};
use super::idb_range_d1p::{
    has_array_cycle, idb_clone, idb_drain, idb_in_range, idb_mk_record, idb_new_store_rec,
    idb_to_range,
};
use super::idb_tx_d1p::{
    idb_new_req, idb_new_tx, idb_queue, idb_store_inst, mark_os_indexes_deleted, push_meta_undo,
};
use super::value_families::{build_iface, seal_iface};

pub(crate) fn idb_db_index_external_refs() -> [RawCb; 12] {
    [
        cb_db_name,
        cb_db_version,
        cb_db_store_names,
        cb_db_close,
        cb_db_create_store,
        cb_db_delete_store,
        cb_db_transaction,
        cb_ix_name_get,
        cb_ix_name_set,
        cb_ix_get_prop,
        cb_ix_op_dispatch,
        cb_ix_prod_dispatch,
    ]
}

// ============================================================================
// IDBDatabase
// ============================================================================

unsafe extern "C" fn cb_db_name(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(d) = idb_brand(scope, global, WM_DB, args.this().into()) else {
        return;
    };
    if let Some(nm) = get_prop(scope, d, "rec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|r| get_prop(scope, r, "name"))
    {
        rv.set(nm);
    }
}

unsafe extern "C" fn cb_db_version(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(d) = idb_brand(scope, global, WM_DB, args.this().into()) else {
        return;
    };
    if let Some(v) = get_prop(scope, d, "rec")
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
        .and_then(|r| get_prop(scope, r, "version"))
    {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_db_store_names(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if idb_brand(scope, global, WM_DB, args.this().into()).is_none() {
        return;
    }
    if let Some(sl) = idb_str_list(scope, global, 1, args.this().into()) {
        rv.set(sl);
    }
}

unsafe extern "C" fn cb_db_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(d) = idb_brand(scope, global, WM_DB, args.this().into()) else {
        return;
    };
    if !get_prop(scope, d, "closed").is_some_and(|v| v.boolean_value(scope)) {
        let tru = v8::Boolean::new(scope, true);
        set_prop(scope, d, "closed", tru.into());
        if let Some(rec) =
            get_prop(scope, d, "rec").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let snap = v8::Array::new(scope, 0);
            if let Some(stores) =
                get_prop(scope, rec, "stores").and_then(|v| Local::<v8::Map>::try_from(v).ok())
            {
                let arr = stores.as_array(scope);
                let mut i = 0u32;
                let mut idx = 0u32;
                while i < arr.length() {
                    if let Some(k) = arr.get_index(scope, i) {
                        snap.set_index(scope, idx, k);
                        idx += 1;
                    }
                    i += 2;
                }
            }
            set_prop(scope, d, "finalStores", snap.into());
            idb_drain(scope, rec);
        }
    }
}

fn idb_need_vtx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    d: Local<'_, v8::Object>,
    meth: &str,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let vtx = get_prop(scope, d, "vtx")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let vt = vtx.and_then(|tx| {
        idb_wm(scope, global, WM_TX)
            .and_then(|wm| wm_get(scope, wm, tx.into()))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    });
    match (vtx, vt) {
        (Some(tx), Some(t))
            if !get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope))
                && !get_prop(scope, t, "aborted").is_some_and(|v| v.boolean_value(scope)) =>
        {
            if get_prop(scope, t, "committing").is_some_and(|v| v.boolean_value(scope)) {
                throw_idb_ex(
                    scope,
                    global,
                    "TransactionInactiveError",
                    meth,
                    "IDBDatabase",
                    "The transaction is not active.",
                );
                return None;
            }
            Some((tx, t))
        }
        _ => {
            throw_idb_ex(
                scope,
                global,
                "InvalidStateError",
                meth,
                "IDBDatabase",
                "The database is not running a version change transaction.",
            );
            None
        }
    }
}

unsafe extern "C" fn cb_db_create_store(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(d) = idb_brand(scope, global, WM_DB, args.this().into()) else {
        return;
    };
    if !idb_argc(scope, args.length(), 1, "createObjectStore", "IDBDatabase") {
        return;
    }
    let Some((vtx, vt)) = idb_need_vtx(scope, global, d, "createObjectStore") else {
        return;
    };
    let Some(nv) = js_to_v8_string(scope, args.get(0)) else {
        return;
    };
    let mut kp: Local<v8::Value> = v8::null(scope).into();
    let mut ai = false;
    let opts = args.get(1);
    if !opts.is_null_or_undefined() {
        let Ok(oo) = Local::<v8::Object>::try_from(opts) else {
            super::convert::fail(
                scope,
                "parameter 2 ('options') is not an object.",
                Some("Failed to execute 'createObjectStore' on 'IDBDatabase'"),
            );
            return;
        };
        let Some(aiv) = get_prop(scope, oo, "autoIncrement") else {
            return;
        };
        ai = aiv.boolean_value(scope);
        let Some(raw_kp) = get_prop(scope, oo, "keyPath") else {
            return;
        };
        if !raw_kp.is_null_or_undefined() {
            let sym_it = v8::Symbol::get_iterator(scope);
            let is_iter = Local::<v8::Object>::try_from(raw_kp)
                .ok()
                .and_then(|o| o.get(scope, sym_it.into()))
                .is_some_and(|v| v.is_function());
            kp = if raw_kp.is_string() {
                raw_kp
            } else if raw_kp.is_array() || is_iter {
                let Some(items) = super::convert::sequence(
                    scope,
                    raw_kp,
                    "Failed to execute 'createObjectStore' on 'IDBDatabase'",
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
                    let Some(s) = js_to_string(scope, el) else {
                        return;
                    };
                    let sv = v8_str(scope, &s);
                    out.set_index(scope, i as u32, sv.into());
                }
                out.into()
            } else {
                let Some(s) = js_to_string(scope, raw_kp) else {
                    return;
                };
                v8_str(scope, &s).into()
            };
            if !idb_valid_path(scope, global, kp) {
                throw_idb_ex(
                    scope,
                    global,
                    "SyntaxError",
                    "createObjectStore",
                    "IDBDatabase",
                    "The keyPath option is not a valid key path.",
                );
                return;
            }
        }
    }
    let Some(stores) = get_prop(scope, d, "rec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|r| get_prop(scope, r, "stores"))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    if stores.has(scope, nv.into()).unwrap_or(false) {
        throw_idb_ex(
            scope,
            global,
            "ConstraintError",
            "createObjectStore",
            "IDBDatabase",
            "An object store with the specified name already exists.",
        );
        return;
    }
    if ai && (kp.is_array() || (kp.is_string() && kp.to_rust_string_lossy(scope).is_empty())) {
        throw_idb_ex(
            scope,
            global,
            "InvalidAccessError",
            "createObjectStore",
            "IDBDatabase",
            "The autoIncrement option was set but the keyPath option was empty or an array.",
        );
        return;
    }
    let srec = idb_new_store_rec(scope, nv, kp, ai);
    let _ = stores.set(scope, nv.into(), srec.into());
    if let Some(sc) = get_prop(scope, vt, "scope").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = sc.add(scope, nv.into());
    }
    if let Some(inst) = idb_store_inst(scope, global, vtx, srec) {
        if let Some(os_bag) = idb_wm(scope, global, WM_OS)
            .and_then(|wm| wm_get(scope, wm, inst.into()))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let tru = v8::Boolean::new(scope, true);
            set_prop(scope, os_bag, "createdInTx", tru.into());
            let uctx = v8::Array::new(scope, 2);
            uctx.set_index(scope, 0, v8::Integer::new(scope, 1).into());
            uctx.set_index(scope, 1, os_bag.into());
            push_meta_undo(scope, vt, uctx);
        }
        rv.set(inst.into());
    }
}

unsafe extern "C" fn cb_db_delete_store(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(d) = idb_brand(scope, global, WM_DB, args.this().into()) else {
        return;
    };
    if !idb_argc(scope, args.length(), 1, "deleteObjectStore", "IDBDatabase") {
        return;
    }
    let Some((_, vt)) = idb_need_vtx(scope, global, d, "deleteObjectStore") else {
        return;
    };
    let Some(nv) = js_to_v8_string(scope, args.get(0)) else {
        return;
    };
    let Some(stores) = get_prop(scope, d, "rec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|r| get_prop(scope, r, "stores"))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let Some(srec) = stores.get(scope, nv.into()).filter(|v| !v.is_undefined()) else {
        throw_idb_ex(
            scope,
            global,
            "NotFoundError",
            "deleteObjectStore",
            "IDBDatabase",
            "The specified object store was not found.",
        );
        return;
    };
    let _ = stores.delete(scope, nv.into());
    if let Some(sc) = get_prop(scope, vt, "scope").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = sc.delete(scope, nv.into());
    }
    if let Some(os_bag) = get_prop(scope, vt, "stores")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .and_then(|m| m.get(scope, srec))
        .filter(|v| !v.is_undefined())
        .and_then(|inst| idb_wm(scope, global, WM_OS).and_then(|wm| wm_get(scope, wm, inst)))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let tru = v8::Boolean::new(scope, true);
        set_prop(scope, os_bag, "deleted", tru.into());
        mark_os_indexes_deleted(scope, global, os_bag, true, false);
        let uctx = v8::Array::new(scope, 2);
        uctx.set_index(scope, 0, v8::Integer::new(scope, 2).into());
        uctx.set_index(scope, 1, os_bag.into());
        push_meta_undo(scope, vt, uctx);
    }
}

unsafe extern "C" fn cb_db_transaction(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(d) = idb_brand(scope, global, WM_DB, args.this().into()) else {
        return;
    };
    if !idb_argc(scope, args.length(), 1, "transaction", "IDBDatabase") {
        return;
    }
    if let Some(vtx) = get_prop(scope, d, "vtx").filter(|v| !v.is_null_or_undefined()) {
        let vtx_open = idb_wm(scope, global, WM_TX)
            .and_then(|wm| wm_get(scope, wm, vtx))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .is_some_and(|t| !get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope)));
        if vtx_open {
            throw_idb_ex(
                scope,
                global,
                "InvalidStateError",
                "transaction",
                "IDBDatabase",
                "A version change transaction is running.",
            );
            return;
        }
    }
    if get_prop(scope, d, "closed").is_some_and(|v| v.boolean_value(scope)) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "transaction",
            "IDBDatabase",
            "The database connection is closing.",
        );
        return;
    }

    let sn_arg = args.get(0);
    let mut names: Vec<Local<v8::String>> = Vec::new();
    if let Ok(s) = Local::<v8::String>::try_from(sn_arg) {
        names.push(s);
    } else if let Ok(so) = Local::<v8::Object>::try_from(sn_arg) {
        let sym_it = v8::Symbol::get_iterator(scope);
        let has_it = so
            .get(scope, sym_it.into())
            .is_some_and(|v| v.is_function());
        if has_it {
            let Some(items) = super::blob_form_d1e::collect_iterable(scope, so.into()) else {
                return;
            };
            for el in items {
                let Some(s) = js_to_v8_string(scope, el) else {
                    return;
                };
                names.push(s);
            }
        } else {
            let Some(s) = js_to_v8_string(scope, sn_arg) else {
                return;
            };
            names.push(s);
        }
    } else {
        let Some(s) = js_to_v8_string(scope, sn_arg) else {
            return;
        };
        names.push(s);
    }

    if names.is_empty() {
        throw_idb_ex(
            scope,
            global,
            "InvalidAccessError",
            "transaction",
            "IDBDatabase",
            "The storeNames parameter was empty.",
        );
        return;
    }
    let Some(rec) = get_prop(scope, d, "rec").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(stores) =
        get_prop(scope, rec, "stores").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    for &nv in &names {
        if !stores.has(scope, nv.into()).unwrap_or(false) {
            throw_idb_ex(
                scope,
                global,
                "NotFoundError",
                "transaction",
                "IDBDatabase",
                "One of the specified object stores was not found.",
            );
            return;
        }
    }

    let mut mode = "readonly".to_string();
    if !args.get(1).is_undefined() {
        let Some(ms) = js_to_string(scope, args.get(1)) else {
            return;
        };
        if ms == "versionchange" {
            throw_type_err(
                scope,
                "Failed to execute 'transaction' on 'IDBDatabase': The mode provided ('versionchange') is not one of 'readonly' or 'readwrite'.",
            );
            return;
        }
        let Some(m) = idb_enum(
            scope,
            args.get(1),
            &["readonly", "readwrite"],
            "IDBTransactionMode",
            "Failed to execute 'transaction' on 'IDBDatabase': ",
        ) else {
            return;
        };
        mode = m;
    }

    let mut dur = "default".to_string();
    let opts = args.get(2);
    if !opts.is_null_or_undefined() {
        if let Ok(oo) = Local::<v8::Object>::try_from(opts) {
            if let Some(dv) = get_prop(scope, oo, "durability").filter(|v| !v.is_undefined()) {
                let Some(d_s) = idb_enum(
                    scope,
                    dv,
                    &["default", "strict", "relaxed"],
                    "IDBTransactionDurability",
                    "Failed to execute 'transaction' on 'IDBDatabase': Failed to read the 'durability' property from 'IDBTransactionOptions': ",
                ) else {
                    return;
                };
                dur = d_s;
            }
        }
    }
    if let Some(tx) = idb_new_tx(scope, global, rec, args.this(), &names, &mode, &dur) {
        rv.set(tx.into());
    }
}

// ============================================================================
// IDBIndex
// ============================================================================

type IdbIndexCtx<'s> = (
    Local<'s, v8::Object>,
    Local<'s, v8::Object>,
    Local<'s, v8::Object>,
    Local<'s, v8::Object>,
    Local<'s, v8::Object>,
);

fn idb_ix<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    self_val: Local<'_, v8::Value>,
    meth: &str,
) -> Option<IdbIndexCtx<'s>> {
    let x = idb_brand(scope, global, WM_IX, self_val)?;
    let store = get_prop(scope, x, "store").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let os = idb_wm(scope, global, WM_OS)
        .and_then(|wm| wm_get(scope, wm, store.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let tx = get_prop(scope, os, "tx").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let t = idb_wm(scope, global, WM_TX)
        .and_then(|wm| wm_get(scope, wm, tx.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if get_prop(scope, x, "deleted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, os, "deleted").is_some_and(|v| v.boolean_value(scope))
    {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            meth,
            "IDBIndex",
            "The index or its object store has been deleted.",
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
            "IDBIndex",
            "The transaction has finished.",
        );
        return None;
    }
    let srec = get_prop(scope, os, "srec").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let irec = get_prop(scope, x, "irec").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    Some((tx, srec, irec, os, x))
}

unsafe extern "C" fn cb_ix_name_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(x) = idb_brand(scope, global, WM_IX, args.this().into()) else {
        return;
    };
    if let Some(nm) = get_prop(scope, x, "name").or_else(|| {
        get_prop(scope, x, "irec")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|ir| get_prop(scope, ir, "name"))
    }) {
        rv.set(nm);
    }
}

unsafe extern "C" fn cb_ix_name_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(x) = idb_brand(scope, global, WM_IX, args.this().into()) else {
        return;
    };
    let (Some(store), Some(irec)) = (
        get_prop(scope, x, "store"),
        get_prop(scope, x, "irec").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(os) = idb_wm(scope, global, WM_OS)
        .and_then(|wm| wm_get(scope, wm, store))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(t) = get_prop(scope, os, "tx")
        .and_then(|tx| idb_wm(scope, global, WM_TX).and_then(|wm| wm_get(scope, wm, tx)))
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
            "Failed to set the 'name' property on 'IDBIndex': The database is not running a version change transaction.",
        );
        return;
    }
    if get_prop(scope, x, "deleted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, os, "deleted").is_some_and(|v| v.boolean_value(scope))
    {
        throw_idb_err(
            scope,
            global,
            "InvalidStateError",
            "Failed to set the 'name' property on 'IDBIndex': The index or its object store has been deleted.",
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
            "Failed to set the 'name' property on 'IDBIndex': The transaction is not active.",
        );
        return;
    }
    let Some(nv) = js_to_v8_string(scope, args.get(0)) else {
        return;
    };
    let cur_k = get_prop(scope, irec, "name").unwrap_or_else(|| v8_str(scope, "").into());
    if cur_k.strict_equals(nv.into()) {
        return;
    }
    let Some(ixs) = get_prop(scope, os, "srec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|sr| get_prop(scope, sr, "indexes"))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    if ixs.has(scope, nv.into()).unwrap_or(false) {
        throw_idb_err(
            scope,
            global,
            "ConstraintError",
            "Failed to set the 'name' property on 'IDBIndex': An index with the specified name already exists.",
        );
        return;
    }
    let uctx = v8::Array::new(scope, 4);
    uctx.set_index(scope, 0, v8::Integer::new(scope, 4).into());
    uctx.set_index(scope, 1, x.into());
    uctx.set_index(scope, 2, irec.into());
    uctx.set_index(scope, 3, cur_k);
    push_meta_undo(scope, t, uctx);
    let _ = ixs.delete(scope, cur_k);
    set_prop(scope, irec, "name", nv.into());
    set_prop(scope, x, "name", nv.into());
    let _ = ixs.set(scope, nv.into(), irec.into());
}

unsafe extern "C" fn cb_ix_get_prop(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(x) = idb_brand(scope, global, WM_IX, args.this().into()) else {
        return;
    };
    let k = args.data().int32_value(scope).unwrap_or(0);
    if k == 0 {
        if let Some(st) = get_prop(scope, x, "store") {
            rv.set(st);
        }
        return;
    }
    if k == 1 {
        if let Some(kp) = get_prop(scope, x, "keyPath").or_else(|| {
            get_prop(scope, x, "irec")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|ir| get_prop(scope, ir, "keyPath"))
        }) {
            rv.set(kp);
        }
        return;
    }
    let field = match k {
        2 => "multiEntry",
        _ => "unique",
    };
    if let Some(v) = get_prop(scope, x, "irec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ir| get_prop(scope, ir, field))
    {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_ix_prod_dispatch(info: *const FunctionCallbackInfo) {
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
    let (Some(srec), Some(irec)) = (
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let range = ctx
        .get_index(scope, 3)
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());

    match op {
        0 | 1 => {
            for r in idb_idx_rows(scope, global, srec, irec) {
                let rk = get_prop(scope, r, "key").unwrap_or_else(|| v8::undefined(scope).into());
                if idb_in_range(scope, global, range, rk) {
                    if op == 0 {
                        let val = get_prop(scope, r, "value")
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        if let Some(cl) = idb_clone(scope, global, val, "get", "IDBIndex") {
                            rv.set(cl);
                        }
                    } else {
                        let pk =
                            get_prop(scope, r, "pk").unwrap_or_else(|| v8::undefined(scope).into());
                        rv.set(idb_clone_key(scope, pk));
                    }
                    return;
                }
            }
            rv.set_undefined();
        }
        2..=4 => {
            let n = ctx
                .get_index(scope, 4)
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
                .get_index(scope, 5)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "next".to_string());
            let raw_rows = idb_idx_rows(scope, global, srec, irec);
            let rows = idb_list(scope, global, raw_rows, range, &dir);
            let take_n = rows.len().min(n);
            let out = v8::Array::new(scope, take_n as i32);
            for (i, r) in rows.into_iter().take(take_n).enumerate() {
                let rk = get_prop(scope, r, "key").unwrap_or_else(|| v8::undefined(scope).into());
                let pk = get_prop(scope, r, "pk").unwrap_or_else(|| v8::undefined(scope).into());
                let val =
                    get_prop(scope, r, "value").unwrap_or_else(|| v8::undefined(scope).into());
                let elem: Local<v8::Value> = if op == 2 {
                    let Some(cl) = idb_clone(scope, global, val, "getAll", "IDBIndex") else {
                        return;
                    };
                    cl
                } else if op == 3 {
                    idb_clone_key(scope, pk)
                } else {
                    let ck = idb_clone_key(scope, rk);
                    let cpk = idb_clone_key(scope, pk);
                    let Some(cl) = idb_clone(scope, global, val, "getAllRecords", "IDBIndex")
                    else {
                        return;
                    };
                    let Some(rec) = idb_mk_record(scope, global, ck, cpk, cl) else {
                        return;
                    };
                    rec.into()
                };
                out.set_index(scope, i as u32, elem);
            }
            rv.set(out.into());
        }
        5 => {
            let cnt = idb_idx_rows(scope, global, srec, irec)
                .into_iter()
                .filter(|r| {
                    let rk =
                        get_prop(scope, *r, "key").unwrap_or_else(|| v8::undefined(scope).into());
                    idb_in_range(scope, global, range, rk)
                })
                .count();
            rv.set(v8::Integer::new_from_unsigned(scope, cnt as u32).into());
        }
        _ => {}
    }
}

// `data` Smi encodes: 0=get, 1=getKey, 2=getAll, 3=getAllKeys, 4=getAllRecords,
// 5=count, 6=openCursor, 7=openKeyCursor
unsafe extern "C" fn cb_ix_op_dispatch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let op = args.data().int32_value(scope).unwrap_or(0);
    let meth = match op {
        0 => "get",
        1 => "getKey",
        2 => "getAll",
        3 => "getAllKeys",
        4 => "getAllRecords",
        5 => "count",
        6 => "openCursor",
        _ => "openKeyCursor",
    };
    if (op == 0 || op == 1) && !idb_argc(scope, args.length(), 1, meth, "IDBIndex") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some((tx, srec, irec, os, x)) = idb_ix(scope, global, args.this().into(), meth) else {
        return;
    };

    if op >= 6 {
        let Ok(range) = idb_to_range(scope, global, args.get(0), meth, "IDBIndex", false) else {
            return;
        };
        let dir = if args.get(1).is_undefined() {
            "next".to_string()
        } else {
            let ctx_s = format!("Failed to execute '{meth}' on 'IDBIndex': ");
            let Some(d) = idb_enum(scope, args.get(1), &IDB_DIRS, "IDBCursorDirection", &ctx_s)
            else {
                return;
            };
            d
        };
        if let Some(req) = idb_open_cursor(
            scope,
            global,
            args.this(),
            tx,
            range,
            &dir,
            op == 7,
            srec,
            Some(irec),
            os,
            Some(x),
        ) {
            rv.set(req.into());
        }
        return;
    }

    let ctx = v8::Array::new(scope, 6);
    ctx.set_index(scope, 0, v8::Integer::new(scope, op).into());
    ctx.set_index(scope, 1, srec.into());
    ctx.set_index(scope, 2, irec.into());

    if op == 0 || op == 1 || op == 5 {
        let Ok(range) = idb_to_range(scope, global, args.get(0), meth, "IDBIndex", op != 5) else {
            return;
        };
        let rv_v: Local<v8::Value> = range
            .map(|r| r.into())
            .unwrap_or_else(|| v8::null(scope).into());
        ctx.set_index(scope, 3, rv_v);
    } else {
        let (a0, a1) = if op == 4 {
            let o = if args.get(0).is_undefined() {
                v8::Object::new(scope).into()
            } else {
                args.get(0)
            };
            (o, v8::undefined(scope).into())
        } else {
            (args.get(0), args.get(1))
        };
        let Some((range, n, dir)) = idb_query_args(scope, global, a0, a1, meth, "IDBIndex") else {
            return;
        };
        let rv_v: Local<v8::Value> = range
            .map(|r| r.into())
            .unwrap_or_else(|| v8::null(scope).into());
        ctx.set_index(scope, 3, rv_v);
        let nv = v8::Number::new(
            scope,
            if n == usize::MAX {
                f64::INFINITY
            } else {
                n as f64
            },
        );
        ctx.set_index(scope, 4, nv.into());
        let dv = v8_str(scope, &dir);
        ctx.set_index(scope, 5, dv.into());
    }

    let Some(req) = idb_new_req(scope, global, "IDBRequest", args.this().into(), Some(tx)) else {
        return;
    };
    if let Some(pf) = v8::Function::builder_raw(cb_ix_prod_dispatch)
        .data(ctx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        idb_queue(scope, global, req, pf);
    }
    rv.set(req.into());
}

pub(super) fn install_idb_db_and_index(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let et_ctor =
        get_prop(scope, global, "EventTarget").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let sym = v8::Symbol::get_to_string_tag(scope);

    // IDBDatabase
    if let Some((db_ctor, db_p)) =
        build_iface(scope, global, "IDBDatabase", 0, cb_idb_illegal_ctor, None)
    {
        inherit_iface(scope, db_ctor, db_p, et_ctor);
        for (prop, cb) in [
            ("name", cb_db_name as RawCb),
            ("version", cb_db_version as RawCb),
            ("objectStoreNames", cb_db_store_names as RawCb),
        ] {
            let gname = format!("get {prop}");
            if let Some(gf) = make_native_fn(scope, cb, &gname, 0, None) {
                def_acc_on(scope, global, db_p, prop, gf, None);
            }
        }
        install_idb_handlers(
            scope,
            global,
            db_p,
            WM_DB,
            &["abort", "close", "error", "versionchange"],
        );
        def_pub_method(scope, db_p, "close", 0, cb_db_close, None);
        def_pub_method(
            scope,
            db_p,
            "createObjectStore",
            1,
            cb_db_create_store,
            None,
        );
        def_pub_method(
            scope,
            db_p,
            "deleteObjectStore",
            1,
            cb_db_delete_store,
            None,
        );
        def_pub_method(scope, db_p, "transaction", 1, cb_db_transaction, None);
        let tv = v8_str(scope, "IDBDatabase");
        let _ = db_p.define_own_property(
            scope,
            sym.into(),
            tv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        seal_iface(scope, db_ctor, db_p);
    }

    // IDBIndex
    if let Some((ix_ctor, ix_p)) =
        build_iface(scope, global, "IDBIndex", 0, cb_idb_illegal_ctor, None)
    {
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_ix_name_get, "get name", 0, None),
            make_native_fn(scope, cb_ix_name_set, "set name", 1, None),
        ) {
            def_acc_on(scope, global, ix_p, "name", gf, Some(sf));
        }
        for (idx, prop) in [
            (0, "objectStore"),
            (1, "keyPath"),
            (2, "multiEntry"),
            (3, "unique"),
        ] {
            let iv = v8::Integer::new(scope, idx);
            let gname = format!("get {prop}");
            if let Some(gf) = make_native_fn(scope, cb_ix_get_prop, &gname, 0, Some(iv.into())) {
                def_acc_on(scope, global, ix_p, prop, gf, None);
            }
        }
        for (op, mname, mlen) in [
            (0, "get", 1),
            (1, "getKey", 1),
            (2, "getAll", 0),
            (3, "getAllKeys", 0),
            (4, "getAllRecords", 0),
            (5, "count", 0),
            (6, "openCursor", 0),
            (7, "openKeyCursor", 0),
        ] {
            let ov = v8::Integer::new(scope, op);
            def_pub_method(scope, ix_p, mname, mlen, cb_ix_op_dispatch, Some(ov.into()));
        }
        let tv = v8_str(scope, "IDBIndex");
        let _ = ix_p.define_own_property(
            scope,
            sym.into(),
            tv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        seal_iface(scope, ix_ctor, ix_p);
    }
}
