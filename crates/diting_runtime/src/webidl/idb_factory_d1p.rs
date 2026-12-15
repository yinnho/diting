//! Phase D1p: Native `IDBFactory`, `globalThis.indexedDB`, and `install_indexeddb`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::idb_cursor_d1p::install_idb_cursors;
use super::idb_db_index_d1p::install_idb_db_and_index;
use super::idb_keys_d1p::{
    cb_idb_illegal_ctor, def_pub_method, idb_argc, idb_cmp, idb_err, idb_st, idb_valid_key_checked,
    idb_wm, install_idb_state, js_to_string, mint_proto_obj, throw_idb_ex, throw_type_err,
    IDB_KEYERR, MAP_REGISTRY, WM_DB, WM_FA, WM_RQ, WM_TX,
};
use super::idb_range_d1p::{
    enqueue_mt, idb_drain, idb_err_event, idb_fire, idb_live_conns, idb_new_event, idb_park,
    idb_persist_meta, idb_record, install_idb_ranges, mint_idb_et,
};
use super::idb_store_d1p::install_idb_store;
use super::idb_tx_d1p::{idb_abort, idb_new_req, idb_new_tx, install_idb_tx};
use super::value_families::{build_iface, seal_iface};

pub(crate) fn idb_factory_external_refs() -> [RawCb; 9] {
    [
        cb_fa_open,
        cb_fa_open_mt,
        cb_fa_upgrade_run,
        cb_fa_upgrade_undo,
        cb_fa_upgrade_ondone,
        cb_fa_delete_db,
        cb_fa_delete_mt,
        cb_fa_databases,
        cb_fa_cmp,
    ]
}

// ============================================================================
// IDBFactory (`open`, `deleteDatabase`, `databases`, `cmp`)
// ============================================================================

fn new_vc_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ty: &str,
    old_v: f64,
    new_v: Option<f64>,
) -> Option<Local<'s, v8::Object>> {
    let ctor = get_prop(scope, global, "IDBVersionChangeEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let tv = v8_str(scope, ty);
    let init = v8::Object::new(scope);
    let ov = v8::Number::new(scope, old_v);
    let nv: Local<v8::Value> = match new_v {
        Some(n) => v8::Number::new(scope, n).into(),
        None => v8::null(scope).into(),
    };
    set_prop(scope, init, "oldVersion", ov.into());
    set_prop(scope, init, "newVersion", nv);
    ctor.new_instance(scope, &[tv.into(), init.into()])
}

fn factory_succeed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Object>,
    db: Local<'_, v8::Object>,
    d: Local<'_, v8::Object>,
    req: Local<'_, v8::Object>,
    rs: Local<'_, v8::Object>,
) {
    if !get_prop(scope, d, "closed").is_some_and(|v| v.boolean_value(scope)) {
        let conns = match get_prop(scope, rec, "conns")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            Some(a) => a,
            None => {
                let a = v8::Array::new(scope, 0);
                set_prop(scope, rec, "conns", a.into());
                a
            }
        };
        conns.set_index(scope, conns.length(), d.into());
    }
    let tru = v8::Boolean::new(scope, true);
    let nul = v8::null(scope);
    set_prop(scope, rs, "done", tru.into());
    set_prop(scope, rs, "result", db.into());
    set_prop(scope, rs, "tx", nul.into());
    set_prop(scope, rs, "error", nul.into());
    if let Some(ev) = idb_new_event(scope, global, "success", false, false) {
        idb_fire(scope, req, ev);
    }
}

unsafe extern "C" fn cb_fa_upgrade_undo(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(rec), Some(cur_v), Some(snap_stores), Some(snap_idx)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1),
        ctx.get_index(scope, 2)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        ctx.get_index(scope, 3)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
    ) else {
        return;
    };
    set_prop(scope, rec, "version", cur_v);
    set_prop(scope, rec, "stores", snap_stores.into());
    let ia = snap_idx.as_array(scope);
    let mut i = 0;
    while i + 1 < ia.length() {
        if let (Some(n), Some(m)) = (ia.get_index(scope, i), ia.get_index(scope, i + 1)) {
            if let Some(sr) = snap_stores
                .get(scope, n)
                .filter(|v| !v.is_undefined())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                set_prop(scope, sr, "indexes", m);
            }
        }
        i += 2;
    }
}

unsafe extern "C" fn cb_fa_upgrade_ondone(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(rec), Some(db), Some(d), Some(req), Some(rs)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 3)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let nul = v8::null(scope);
    set_prop(scope, d, "vtx", nul.into());
    let how = args.get(0).to_rust_string_lossy(scope);
    let was_closed = get_prop(scope, d, "closed").is_some_and(|v| v.boolean_value(scope));
    if how == "complete" && !was_closed {
        idb_persist_meta(scope, global, rec);
        factory_succeed(scope, global, rec, db, d, req, rs);
    } else {
        if how == "complete" {
            idb_persist_meta(scope, global, rec);
        }
        let tru = v8::Boolean::new(scope, true);
        set_prop(scope, d, "closed", tru.into());
        let undef = v8::undefined(scope);
        set_prop(scope, rs, "result", undef.into());
        set_prop(scope, rs, "tx", nul.into());
        let err = idb_err(scope, global, "AbortError", "The transaction was aborted.");
        set_prop(scope, rs, "error", err);
        if let Some(ev) = idb_err_event(scope, global) {
            idb_fire(scope, req, ev);
        }
        idb_drain(scope, rec);
    }
}

fn start_upgrade_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) {
    let (Some(rec), Some(db), Some(d), Some(req), Some(rs)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 3)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let current = ctx
        .get_index(scope, 5)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let tv = ctx
        .get_index(scope, 6)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(1.0);

    let tru = v8::Boolean::new(scope, true);
    set_prop(scope, rs, "done", tru.into());
    let snap_stores = v8::Map::new(scope);
    let snap_idx = v8::Map::new(scope);
    if let Some(stores) =
        get_prop(scope, rec, "stores").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let sa = stores.as_array(scope);
        let mut i = 0;
        while i + 1 < sa.length() {
            if let (Some(n), Some(sr_v)) = (sa.get_index(scope, i), sa.get_index(scope, i + 1)) {
                let _ = snap_stores.set(scope, n, sr_v);
                if let Some(ix_m) = Local::<v8::Object>::try_from(sr_v)
                    .ok()
                    .and_then(|sr| get_prop(scope, sr, "indexes"))
                    .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                {
                    let ic = v8::Map::new(scope);
                    let ia = ix_m.as_array(scope);
                    let mut j = 0;
                    while j + 1 < ia.length() {
                        if let (Some(ik), Some(iv)) =
                            (ia.get_index(scope, j), ia.get_index(scope, j + 1))
                        {
                            let _ = ic.set(scope, ik, iv);
                        }
                        j += 2;
                    }
                    let _ = snap_idx.set(scope, n, ic.into());
                }
            }
            i += 2;
        }
    }

    let Some(vtx) = idb_new_tx(scope, global, rec, db, &[], "versionchange", "default") else {
        return;
    };
    let Some(vt) = idb_wm(scope, global, WM_TX)
        .and_then(|wm| wm_get(scope, wm, vtx.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    set_prop(scope, d, "vtx", vtx.into());

    let uctx = v8::Array::new(scope, 4);
    uctx.set_index(scope, 0, rec.into());
    uctx.set_index(scope, 1, v8::Number::new(scope, current).into());
    uctx.set_index(scope, 2, snap_stores.into());
    uctx.set_index(scope, 3, snap_idx.into());
    if let (Some(undo), Some(uf)) = (
        get_prop(scope, vt, "undo").and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        v8::Function::builder_raw(cb_fa_upgrade_undo)
            .data(uctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) {
        undo.set_index(scope, undo.length(), uf.into());
    }

    let dctx = v8::Array::new(scope, 5);
    dctx.set_index(scope, 0, rec.into());
    dctx.set_index(scope, 1, db.into());
    dctx.set_index(scope, 2, d.into());
    dctx.set_index(scope, 3, req.into());
    dctx.set_index(scope, 4, rs.into());
    if let Some(od_fn) = v8::Function::builder_raw(cb_fa_upgrade_ondone)
        .data(dctx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        set_prop(scope, vt, "onDone", od_fn.into());
    }

    set_prop(scope, rs, "result", db.into());
    set_prop(scope, rs, "tx", vtx.into());
    set_prop(scope, rec, "version", v8::Number::new(scope, tv).into());

    let tap = get_prop(scope, global, "__diting_etErrTap")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(tp) = tap {
        let act = get_prop(scope, tp, "active")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        set_prop(scope, tp, "active", v8::Integer::new(scope, act + 1).into());
        set_prop(scope, tp, "err", v8::null(scope).into());
    }
    if let Some(ev) = new_vc_event(scope, global, "upgradeneeded", current, Some(tv)) {
        idb_fire(scope, req, ev);
    }
    if let Some(tp) = tap {
        let act = get_prop(scope, tp, "active")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(1);
        set_prop(scope, tp, "active", v8::Integer::new(scope, act - 1).into());
        let had_err = get_prop(scope, tp, "err").is_some_and(|v| !v.is_null_or_undefined());
        if had_err {
            set_prop(scope, tp, "err", v8::null(scope).into());
            let err = idb_err(
                scope,
                global,
                "AbortError",
                "Version change transaction was aborted in upgradeneeded event handler.",
            );
            idb_abort(scope, global, vtx, Some(err));
        }
    }
}

unsafe extern "C" fn cb_fa_upgrade_run(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) {
        let global = scope.get_current_context().global(scope);
        start_upgrade_impl(scope, global, ctx);
    }
}

unsafe extern "C" fn cb_fa_open_mt(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(nm_v), Some(target_v), Some(req)) = (
        ctx.get_index(scope, 0),
        ctx.get_index(scope, 1),
        ctx.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let nm = nm_v.to_rust_string_lossy(scope);
    let (Some(rec), Some(rs)) = (
        idb_record(scope, global, &nm),
        idb_wm(scope, global, WM_RQ)
            .and_then(|wm| wm_get(scope, wm, req.into()))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };

    let current = get_prop(scope, rec, "version")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let tv = if target_v.is_undefined() {
        if current == 0.0 {
            1.0
        } else {
            current
        }
    } else {
        target_v.number_value(scope).unwrap_or(1.0)
    };

    if tv < current {
        let tru = v8::Boolean::new(scope, true);
        set_prop(scope, rs, "done", tru.into());
        let err = idb_err(
            scope,
            global,
            "VersionError",
            &format!(
                "The requested version ({}) is less than the existing version ({}).",
                tv as u64, current as u64
            ),
        );
        set_prop(scope, rs, "error", err);
        if let Some(ev) = idb_err_event(scope, global) {
            idb_fire(scope, req, ev);
        }
        return;
    }

    let (Some(db), Some(db_wm)) = (
        mint_idb_et(scope, global, "IDBDatabase"),
        idb_wm(scope, global, WM_DB),
    ) else {
        return;
    };
    let d = v8::Object::new(scope);
    let nul = v8::null(scope);
    let h = v8::Object::with_prototype_and_properties(scope, nul.into(), &[], &[]);
    set_prop(scope, d, "rec", rec.into());
    set_prop(scope, d, "db", db.into());
    let fls = v8::Boolean::new(scope, false);
    set_prop(scope, d, "closed", fls.into());
    set_prop(scope, d, "vtx", nul.into());
    set_prop(scope, d, "h", h.into());
    wm_set(scope, db_wm, db.into(), d.into());

    if tv > current {
        let up_ctx = v8::Array::new(scope, 7);
        up_ctx.set_index(scope, 0, rec.into());
        up_ctx.set_index(scope, 1, db.into());
        up_ctx.set_index(scope, 2, d.into());
        up_ctx.set_index(scope, 3, req.into());
        up_ctx.set_index(scope, 4, rs.into());
        up_ctx.set_index(scope, 5, v8::Number::new(scope, current).into());
        up_ctx.set_index(scope, 6, v8::Number::new(scope, tv).into());

        let blockers = idb_live_conns(scope, rec);
        if !blockers.is_empty() {
            for c in blockers {
                if let (Some(cdb), Some(ev)) = (
                    get_prop(scope, c, "db").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    new_vc_event(scope, global, "versionchange", current, Some(tv)),
                ) {
                    idb_fire(scope, cdb, ev);
                }
            }
            if !idb_live_conns(scope, rec).is_empty() {
                if let Some(run_fn) = v8::Function::builder_raw(cb_fa_upgrade_run)
                    .data(up_ctx.into())
                    .constructor_behavior(v8::ConstructorBehavior::Throw)
                    .build(scope)
                {
                    idb_park(scope, rec, run_fn);
                }
                if let Some(ev) = new_vc_event(scope, global, "blocked", current, Some(tv)) {
                    idb_fire(scope, req, ev);
                }
                return;
            }
        }
        start_upgrade_impl(scope, global, up_ctx);
    } else {
        factory_succeed(scope, global, rec, db, d, req, rs);
    }
}

fn factory_gate(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    self_val: Local<'_, v8::Value>,
) -> bool {
    if idb_wm(scope, global, WM_FA)
        .and_then(|wm| wm_get(scope, wm, self_val))
        .is_none_or(|v| v.is_undefined())
    {
        throw_type_err(scope, "Illegal invocation");
        return false;
    }
    true
}

unsafe extern "C" fn cb_fa_open(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if !factory_gate(scope, global, args.this().into()) {
        return;
    }
    if !idb_argc(scope, args.length(), 1, "open", "IDBFactory") {
        return;
    }
    let Some(nm) = js_to_string(scope, args.get(0)) else {
        return;
    };
    let mut target_v: Local<v8::Value> = v8::undefined(scope).into();
    if !args.get(1).is_undefined() {
        let Some(raw_n) = args.get(1).number_value(scope) else {
            return;
        };
        let n = raw_n.trunc();
        if !n.is_finite() || n < 0.0 || n > 9007199254740991.0 {
            throw_type_err(
                scope,
                "Failed to execute 'open' on 'IDBFactory': Value is outside the 'unsigned long long' value range.",
            );
            return;
        }
        if n == 0.0 {
            throw_type_err(
                scope,
                "Failed to execute 'open' on 'IDBFactory': The version provided must not be 0.",
            );
            return;
        }
        target_v = v8::Number::new(scope, n).into();
    }

    let nul = v8::null(scope);
    let Some(req) = idb_new_req(scope, global, "IDBOpenDBRequest", nul.into(), None) else {
        return;
    };
    let ctx = v8::Array::new(scope, 3);
    let nv = v8_str(scope, &nm);
    ctx.set_index(scope, 0, nv.into());
    ctx.set_index(scope, 1, target_v);
    ctx.set_index(scope, 2, req.into());
    enqueue_mt(scope, cb_fa_open_mt, ctx.into());
    rv.set(req.into());
}

unsafe extern "C" fn cb_fa_delete_mt(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(nm_v), Some(req)) = (
        ctx.get_index(scope, 0),
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let is_parked_run = ctx
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    let global = scope.get_current_context().global(scope);
    let nm = nm_v.to_rust_string_lossy(scope);
    let (Some(rec), Some(rs)) = (
        idb_record(scope, global, &nm),
        idb_wm(scope, global, WM_RQ)
            .and_then(|wm| wm_get(scope, wm, req.into()))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let old_v = if is_parked_run {
        ctx.get_index(scope, 3)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0)
    } else {
        get_prop(scope, rec, "version")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0)
    };

    if !is_parked_run {
        let blockers = idb_live_conns(scope, rec);
        if !blockers.is_empty() {
            for c in blockers {
                if let (Some(cdb), Some(ev)) = (
                    get_prop(scope, c, "db").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    new_vc_event(scope, global, "versionchange", old_v, None),
                ) {
                    idb_fire(scope, cdb, ev);
                }
            }
            if !idb_live_conns(scope, rec).is_empty() {
                let pctx = v8::Array::new(scope, 4);
                pctx.set_index(scope, 0, nm_v);
                pctx.set_index(scope, 1, req.into());
                pctx.set_index(scope, 2, v8::Boolean::new(scope, true).into());
                pctx.set_index(scope, 3, v8::Number::new(scope, old_v).into());
                if let Some(run_fn) = v8::Function::builder_raw(cb_fa_delete_mt)
                    .data(pctx.into())
                    .constructor_behavior(v8::ConstructorBehavior::Throw)
                    .build(scope)
                {
                    idb_park(scope, rec, run_fn);
                }
                if let Some(ev) = new_vc_event(scope, global, "blocked", old_v, None) {
                    idb_fire(scope, req, ev);
                }
                return;
            }
        }
    }

    {
        v8::tc_scope!(let tc, scope);
        super::idb_range_d1p::idb_meta_write(tc, global, "remove", &nm, None);
        if tc.has_caught() {
            tc.reset();
        }
    }
    if let Some(reg_map) = idb_st(scope, global)
        .and_then(|a| a.get_index(scope, MAP_REGISTRY))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let _ = reg_map.delete(scope, nm_v);
    }
    let tru = v8::Boolean::new(scope, true);
    set_prop(scope, rs, "done", tru.into());
    let undef = v8::undefined(scope);
    set_prop(scope, rs, "result", undef.into());
    if let Some(ev) = new_vc_event(scope, global, "success", old_v, None) {
        idb_fire(scope, req, ev);
    }
}

unsafe extern "C" fn cb_fa_delete_db(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if !factory_gate(scope, global, args.this().into()) {
        return;
    }
    if !idb_argc(scope, args.length(), 1, "deleteDatabase", "IDBFactory") {
        return;
    }
    let Some(nm) = js_to_string(scope, args.get(0)) else {
        return;
    };
    let nul = v8::null(scope);
    let Some(req) = idb_new_req(scope, global, "IDBOpenDBRequest", nul.into(), None) else {
        return;
    };
    let ctx = v8::Array::new(scope, 2);
    let nv = v8_str(scope, &nm);
    ctx.set_index(scope, 0, nv.into());
    ctx.set_index(scope, 1, req.into());
    enqueue_mt(scope, cb_fa_delete_mt, ctx.into());
    rv.set(req.into());
}

unsafe extern "C" fn cb_fa_databases(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if idb_wm(scope, global, WM_FA)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .is_none_or(|v| v.is_undefined())
    {
        if let Some(res) = v8::PromiseResolver::new(scope) {
            let msg = v8_str(scope, "Illegal invocation");
            let err = v8::Exception::type_error(scope, msg);
            let _ = res.reject(scope, err);
            rv.set(res.get_promise(scope).into());
        }
        return;
    }
    let out = v8::Array::new(scope, 0);
    {
        v8::tc_scope!(let tc, scope);
        if let Some(entries) = super::idb_range_d1p::idb_meta_read_all(tc, global) {
            if let Some(keys) =
                entries.get_own_property_names(tc, v8::GetPropertyNamesArgs::default())
            {
                let mut idx = 0u32;
                for i in 0..keys.length() {
                    if let Some(kv) = keys.get_index(tc, i).filter(|v| v.is_string()) {
                        let nm = kv.to_rust_string_lossy(tc);
                        let mut ver = 0.0;
                        if let Some(raw) = entries
                            .get(tc, kv)
                            .and_then(|v| Local::<v8::String>::try_from(v).ok())
                        {
                            if let Some(parsed) = v8::json::parse(tc, raw)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                ver = get_prop(tc, parsed, "v")
                                    .and_then(|v| v.number_value(tc))
                                    .filter(|n| n.is_finite() && *n >= 0.0)
                                    .map(|n| n.trunc())
                                    .unwrap_or(0.0);
                            }
                        }
                        if tc.has_caught() {
                            tc.reset();
                        }
                        let entry = v8::Object::new(tc);
                        let nv = v8_str(tc, &nm);
                        set_prop(tc, entry, "name", nv.into());
                        let vv = v8::Number::new(tc, ver);
                        set_prop(tc, entry, "version", vv.into());
                        out.set_index(tc, idx, entry.into());
                        idx += 1;
                    }
                }
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let p = res.get_promise(scope);
        res.resolve(scope, out.into());
        rv.set(p.into());
    }
}

unsafe extern "C" fn cb_fa_cmp(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if !factory_gate(scope, global, args.this().into()) {
        return;
    }
    if !idb_argc(scope, args.length(), 2, "cmp", "IDBFactory") {
        return;
    }
    let a = args.get(0);
    let b = args.get(1);
    let mut s1 = Vec::new();
    match idb_valid_key_checked(scope, a, &mut s1) {
        Ok(true) => {}
        Ok(false) => {
            throw_idb_ex(scope, global, "DataError", "cmp", "IDBFactory", IDB_KEYERR);
            return;
        }
        Err(()) => return,
    }
    let mut s2 = Vec::new();
    match idb_valid_key_checked(scope, b, &mut s2) {
        Ok(true) => {}
        Ok(false) => {
            throw_idb_ex(scope, global, "DataError", "cmp", "IDBFactory", IDB_KEYERR);
            return;
        }
        Err(()) => return,
    }
    let c = idb_cmp(scope, a, b);
    let cv = v8::Integer::new(scope, c);
    rv.set(cv.into());
}

// ============================================================================
// Public installer
// ============================================================================

pub fn install_indexeddb(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    install_idb_state(scope, global);
    install_idb_ranges(scope, global);
    install_idb_tx(scope, global);
    install_idb_cursors(scope, global);
    install_idb_db_and_index(scope, global);
    install_idb_store(scope, global);
    let sym = v8::Symbol::get_to_string_tag(scope);
    // IDBFactory & globalThis.indexedDB
    if let Some((fa_ctor, fa_p)) =
        build_iface(scope, global, "IDBFactory", 0, cb_idb_illegal_ctor, None)
    {
        def_pub_method(scope, fa_p, "open", 1, cb_fa_open, None);
        def_pub_method(scope, fa_p, "deleteDatabase", 1, cb_fa_delete_db, None);
        def_pub_method(scope, fa_p, "databases", 0, cb_fa_databases, None);
        def_pub_method(scope, fa_p, "cmp", 2, cb_fa_cmp, None);
        let tv = v8_str(scope, "IDBFactory");
        let _ = fa_p.define_own_property(
            scope,
            sym.into(),
            tv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        seal_iface(scope, fa_ctor, fa_p);

        if let (Some(factory), Some(fa_wm)) = (
            mint_proto_obj(scope, global, "IDBFactory"),
            idb_wm(scope, global, WM_FA),
        ) {
            let tru = v8::Boolean::new(scope, true);
            wm_set(scope, fa_wm, factory.into(), tru.into());
            set_prop(scope, global, "indexedDB", factory.into());
        }
    }
}
