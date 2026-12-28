//! Native `IDBFactory`, `globalThis.indexedDB`, and `install_indexeddb`.

use crate::webidl::core::v8_util::{
    as_arr, as_map, as_obj, as_str, idx_bool, idx_f64, idx_map, idx_obj, priv_get_obj, prop_arr,
    prop_bool, prop_f64, prop_fn, prop_i32, prop_map, prop_obj, set_prop_bool, set_prop_f64,
    set_prop_i32, set_prop_str, webidl_cb,
};
use v8::{Local, PropertyAttribute};

use super::idb_cursor::install_idb_cursors;
use super::idb_db_index::install_idb_db_and_index;
use super::idb_keys::{
    IDB_KEYERR, MAP_REGISTRY, WM_DB, WM_FA, WM_RQ, WM_TX, cb_idb_illegal_ctor, def_pub_method,
    idb_argc, idb_cmp, idb_err, idb_get_obj, idb_has, idb_set, idb_st, idb_valid_key_checked,
    install_idb_state, js_to_string, mint_proto_obj, throw_idb_ex, throw_type_err,
};
use super::idb_range::{
    enqueue_task, idb_err_event, idb_fire, idb_live_conns, idb_new_event, idb_park, idb_park_front,
    idb_persist_meta, idb_record, idb_registry_key, idb_schedule_deactivate, install_idb_ranges,
    mint_idb_et,
};
use super::idb_store::install_idb_store;
use super::idb_tx::{idb_abort, idb_new_req, idb_new_tx, install_idb_tx};
use crate::webidl::core::value_families::{build_iface, seal_iface};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_fa_open, cb_fa_open_mt, cb_fa_upgrade_run, cb_fa_upgrade_undo, cb_fa_upgrade_ondone,
    cb_fa_delete_db, cb_fa_delete_mt, cb_fa_databases, cb_fa_cmp,
);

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
    let ctor = prop_fn(scope, global, "IDBVersionChangeEvent")?;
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
    if !prop_bool(scope, d, "closed") {
        let conns = match prop_arr(scope, rec, "conns") {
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

webidl_cb!(fn cb_fa_upgrade_undo(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let (Some(rec), Some(cur_v), Some(snap_stores), Some(snap_idx)) = (
        idx_obj(scope, ctx, 0),
        ctx.get_index(scope, 1),
        idx_map(scope, ctx, 2),
        idx_map(scope, ctx, 3),
    ) else {
        return None;
    };
    set_prop(scope, rec, "version", cur_v);
    set_prop(scope, rec, "stores", snap_stores.into());
    let ia = snap_idx.as_array(scope);
    let mut i = 0;
    while i + 1 < ia.length() {
        if let (Some(n), Some(m)) = (ia.get_index(scope, i), ia.get_index(scope, i + 1))
            && let Some(sr) = snap_stores
                .get(scope, n)
                .filter(|v| !v.is_undefined())
                .and_then(as_obj)
            {
                set_prop(scope, sr, "indexes", m);
                if let Some(im) = as_map(m) {
                    let ex = v8::Map::new(scope);
                    let arr = im.as_array(scope);
                    let mut j = 0;
                    while j + 1 < arr.length() {
                        if let (Some(k), Some(v)) = (arr.get_index(scope, j), arr.get_index(scope, j + 1)) {
                            let _ = ex.set(scope, k, v);
                        }
                        j += 2;
                    }
                    set_prop(scope, sr, "execIndexes", ex.into());
                }
            }
        i += 2;
    }
});

webidl_cb!(fn cb_fa_upgrade_ondone(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let (Some(rec), Some(db), Some(d), Some(req), Some(rs)) = (
        idx_obj(scope, ctx, 0),
        idx_obj(scope, ctx, 1),
        idx_obj(scope, ctx, 2),
        idx_obj(scope, ctx, 3),
        idx_obj(scope, ctx, 4),
    ) else {
        return None;
    };
    let global = scope.get_current_context().global(scope);
    let nul = v8::null(scope);
    set_prop(scope, d, "vtx", nul.into());
    set_prop_bool(scope, rec, "upgrading", false);
    let how = args.get(0).to_rust_string_lossy(scope);
    let was_closed = prop_bool(scope, d, "closed");
    if how == "complete" && !was_closed {
        idb_persist_meta(scope, global, rec);
        factory_succeed(scope, global, rec, db, d, req, rs);
        super::idb_range::idb_drain_next(scope, rec);
    } else {
        if how == "complete" {
            idb_persist_meta(scope, global, rec);
        }
        set_prop_bool(scope, d, "closed", true);
        let undef = v8::undefined(scope);
        set_prop(scope, rs, "result", undef.into());
        set_prop(scope, rs, "tx", nul.into());
        let err = idb_err(scope, global, "AbortError", "The transaction was aborted.");
        set_prop(scope, rs, "error", err);
        if let Some(ev) = idb_err_event(scope, global) {
            idb_fire(scope, req, ev);
        }
        super::idb_range::idb_drain_next(scope, rec);
    }
});

fn start_upgrade_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) {
    let (Some(rec), Some(db), Some(d), Some(req), Some(rs)) = (
        idx_obj(scope, ctx, 0),
        idx_obj(scope, ctx, 1),
        idx_obj(scope, ctx, 2),
        idx_obj(scope, ctx, 3),
        idx_obj(scope, ctx, 4),
    ) else {
        return;
    };
    let current = idx_f64(scope, ctx, 5).unwrap_or(0.0);
    let tv = idx_f64(scope, ctx, 6).unwrap_or(1.0);

    set_prop_bool(scope, rec, "upgrading", true);
    set_prop_bool(scope, rs, "done", true);
    let snap_stores = v8::Map::new(scope);
    let snap_idx = v8::Map::new(scope);
    if let Some(stores) = prop_map(scope, rec, "stores") {
        let sa = stores.as_array(scope);
        let mut i = 0;
        while i + 1 < sa.length() {
            if let (Some(n), Some(sr_v)) = (sa.get_index(scope, i), sa.get_index(scope, i + 1)) {
                let _ = snap_stores.set(scope, n, sr_v);
                if let Some(ix_m) = as_obj(sr_v)
                    .and_then(|sr| get_prop(scope, sr, "indexes"))
                    .and_then(as_map)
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
    let Some(vt) = idb_get_obj(scope, WM_TX, vtx.into()) else {
        return;
    };
    set_prop(scope, d, "vtx", vtx.into());

    let uctx = v8::Array::new(scope, 4);
    uctx.set_index(scope, 0, rec.into());
    uctx.set_index(scope, 1, v8::Number::new(scope, current).into());
    uctx.set_index(scope, 2, snap_stores.into());
    uctx.set_index(scope, 3, snap_idx.into());
    if let (Some(undo), Some(uf)) = (
        prop_arr(scope, vt, "undo"),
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
    set_prop_f64(scope, rec, "version", tv);

    let tap = priv_get_obj(scope, global, b"diting#g:etErrTap");
    if let Some(tp) = tap {
        let act = prop_i32(scope, tp, "active").unwrap_or(0);
        set_prop_i32(scope, tp, "active", act + 1);
        set_prop(scope, tp, "err", v8::null(scope).into());
    }
    let prev_depth = prop_i32(scope, vt, "dispatchDepth").unwrap_or(0);
    set_prop_i32(scope, vt, "dispatchDepth", prev_depth + 1);
    set_prop_bool(scope, vt, "active", true);
    if let Some(ev) = new_vc_event(scope, global, "upgradeneeded", current, Some(tv)) {
        idb_fire(scope, req, ev);
    }
    let next_depth = (prop_i32(scope, vt, "dispatchDepth").unwrap_or(1) - 1).max(0);
    set_prop_i32(scope, vt, "dispatchDepth", next_depth);
    if next_depth == 0 {
        idb_schedule_deactivate(scope, global, vt);
    }
    if let Some(tp) = tap {
        let act = prop_i32(scope, tp, "active").unwrap_or(1);
        set_prop_i32(scope, tp, "active", act - 1);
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

webidl_cb!(fn cb_fa_upgrade_run(scope, args) {
    if let Some(ctx) = as_arr(args.data()) {
        let global = scope.get_current_context().global(scope);
        start_upgrade_impl(scope, global, ctx);
    }
});

const PRIV_IDB_WIN: &[u8] = b"diting#idbWin";

fn idb_factory_storage_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    factory: Local<'_, v8::Object>,
) -> String {
    let owner_win = priv_get_obj(scope, factory, PRIV_IDB_WIN).unwrap_or(global);
    if let Some((_orig, key)) =
        super::storage_partition::win_storage_identity(scope, global, owner_win)
    {
        return key;
    }
    super::storage_api::storage_origin(scope, owner_win)
        .or_else(|| super::storage_api::storage_origin(scope, global))
        .unwrap_or_default()
}

/// Mint a per-window `IDBFactory` bound to `owner_win` for origin/storage-partition
/// isolation across same-origin, cross-origin, `about:blank`, and popup frames.
pub(crate) fn make_window_idb_factory<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner_win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let factory = mint_proto_obj(scope, global, "IDBFactory")?;
    let tru = v8::Boolean::new(scope, true);
    idb_set(scope, WM_FA, factory, tru.into());
    crate::webidl::core::v8_util::priv_set(scope, factory, PRIV_IDB_WIN, owner_win.into());
    Some(factory)
}

webidl_cb!(fn cb_fa_open_mt(scope, args) {
    let Some(ctx) = as_arr(args.data()) else {
        return;
    };
    let (Some(nm_v), Some(target_v), Some(req)) = (
        ctx.get_index(scope, 0),
        ctx.get_index(scope, 1),
        idx_obj(scope, ctx, 2),
    ) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let nm = nm_v.to_rust_string_lossy(scope);
    let sk = ctx
        .get_index(scope, 4)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let (Some(rec), Some(rs)) = (
        idb_record(scope, global, &sk, &nm),
        idb_get_obj(scope, WM_RQ, req.into()),
    ) else {
        return;
    };
    let is_queued_resume = idx_bool(scope, ctx, 3);
    let has_parked = prop_arr(scope, rec, "parked").is_some_and(|p| p.length() > 0);
    if prop_bool(scope, rec, "upgrading") || (!is_queued_resume && has_parked) {
        let pctx = v8::Array::new(scope, 5);
        pctx.set_index(scope, 0, nm_v);
        pctx.set_index(scope, 1, target_v);
        pctx.set_index(scope, 2, req.into());
        pctx.set_index(scope, 3, v8::Boolean::new(scope, true).into());
        let sk_v = v8_str(scope, &sk);
        pctx.set_index(scope, 4, sk_v.into());
        if let Some(run_fn) = v8::Function::builder_raw(cb_fa_open_mt)
            .data(pctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            idb_park(scope, rec, run_fn);
        }
        return;
    }

    let current = prop_f64(scope, rec, "version").unwrap_or(0.0);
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
        set_prop_bool(scope, rs, "done", true);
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

    let Some(db) = mint_idb_et(scope, global, "IDBDatabase") else {
        return;
    };
    let d = v8::Object::new(scope);
    let nul = v8::null(scope);
    let h = v8::Object::with_prototype_and_properties(scope, nul.into(), &[], &[]);
    set_prop(scope, d, "rec", rec.into());
    set_prop(scope, d, "db", db.into());
    set_prop_bool(scope, d, "closed", false);
    set_prop(scope, d, "vtx", nul.into());
    set_prop(scope, d, "h", h.into());
    idb_set(scope, WM_DB, db, d.into());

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
                    prop_obj(scope, c, "db"),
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
                    idb_park_front(scope, rec, run_fn);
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
        super::idb_range::idb_drain_next(scope, rec);
    }
});

fn factory_gate(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    self_val: Local<'_, v8::Value>,
) -> bool {
    if !idb_has(scope, WM_FA, self_val) {
        throw_type_err(scope, "Illegal invocation");
        return false;
    }
    true
}

webidl_cb!(fn cb_fa_open(scope, global, args, mut rv) -> Option<()> {
    if !factory_gate(scope, global, args.this().into()) {
        return None;
    }
    if !idb_argc(scope, args.length(), 1, "open", "IDBFactory") {
        return None;
    }
    let nm = js_to_string(scope, args.get(0))?;
    let mut target_v: Local<v8::Value> = v8::undefined(scope).into();
    if !args.get(1).is_undefined() {
        let raw_n = args.get(1).number_value(scope)?;
        let n = raw_n.trunc();
        if !n.is_finite() || n < 0.0 || n > 9007199254740991.0 {
            throw_type_err(
                scope,
                "Failed to execute 'open' on 'IDBFactory': Value is outside the 'unsigned long long' value range.",
            );
            return None;
        }
        if n == 0.0 {
            throw_type_err(
                scope,
                "Failed to execute 'open' on 'IDBFactory': The version provided must not be 0.",
            );
            return None;
        }
        target_v = v8::Number::new(scope, n).into();
    }

    let sk = idb_factory_storage_key(scope, global, args.this());
    let nul = v8::null(scope);
    let req = idb_new_req(scope, global, "IDBOpenDBRequest", nul.into(), None)?;
    let ctx = v8::Array::new(scope, 5);
    let nv = v8_str(scope, &nm);
    ctx.set_index(scope, 0, nv.into());
    ctx.set_index(scope, 1, target_v);
    ctx.set_index(scope, 2, req.into());
    ctx.set_index(scope, 3, v8::Boolean::new(scope, false).into());
    let sk_v = v8_str(scope, &sk);
    ctx.set_index(scope, 4, sk_v.into());
    enqueue_task(scope, global, cb_fa_open_mt, ctx.into());
    rv.set(req.into());
});

webidl_cb!(fn cb_fa_delete_mt(scope, args) {
    let Some(ctx) = as_arr(args.data()) else {
        return;
    };
    let (Some(nm_v), Some(req)) = (ctx.get_index(scope, 0), idx_obj(scope, ctx, 1)) else {
        return;
    };
    let is_parked_run = idx_bool(scope, ctx, 2);
    let is_queued_resume = idx_bool(scope, ctx, 4);
    let sk = ctx
        .get_index(scope, 5)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let global = scope.get_current_context().global(scope);
    let nm = nm_v.to_rust_string_lossy(scope);
    let (Some(rec), Some(rs)) = (
        idb_record(scope, global, &sk, &nm),
        idb_get_obj(scope, WM_RQ, req.into()),
    ) else {
        return;
    };
    let has_parked = prop_arr(scope, rec, "parked").is_some_and(|p| p.length() > 0);
    if !is_parked_run && (prop_bool(scope, rec, "upgrading") || (!is_queued_resume && has_parked)) {
        let pctx = v8::Array::new(scope, 6);
        pctx.set_index(scope, 0, nm_v);
        pctx.set_index(scope, 1, req.into());
        pctx.set_index(scope, 2, v8::Boolean::new(scope, false).into());
        pctx.set_index(scope, 3, v8::Number::new(scope, 0.0).into());
        pctx.set_index(scope, 4, v8::Boolean::new(scope, true).into());
        let sk_v = v8_str(scope, &sk);
        pctx.set_index(scope, 5, sk_v.into());
        if let Some(run_fn) = v8::Function::builder_raw(cb_fa_delete_mt)
            .data(pctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            idb_park(scope, rec, run_fn);
        }
        return;
    }
    let old_v = if is_parked_run {
        idx_f64(scope, ctx, 3).unwrap_or(0.0)
    } else {
        prop_f64(scope, rec, "version").unwrap_or(0.0)
    };

    if !is_parked_run {
        let blockers = idb_live_conns(scope, rec);
        if !blockers.is_empty() {
            for c in blockers {
                if let (Some(cdb), Some(ev)) = (
                    prop_obj(scope, c, "db"),
                    new_vc_event(scope, global, "versionchange", old_v, None),
                ) {
                    idb_fire(scope, cdb, ev);
                }
            }
            if !idb_live_conns(scope, rec).is_empty() {
                let pctx = v8::Array::new(scope, 6);
                pctx.set_index(scope, 0, nm_v);
                pctx.set_index(scope, 1, req.into());
                pctx.set_index(scope, 2, v8::Boolean::new(scope, true).into());
                pctx.set_index(scope, 3, v8::Number::new(scope, old_v).into());
                pctx.set_index(scope, 4, v8::Boolean::new(scope, true).into());
                let sk_v = v8_str(scope, &sk);
                pctx.set_index(scope, 5, sk_v.into());
                if let Some(run_fn) = v8::Function::builder_raw(cb_fa_delete_mt)
                    .data(pctx.into())
                    .constructor_behavior(v8::ConstructorBehavior::Throw)
                    .build(scope)
                {
                    idb_park_front(scope, rec, run_fn);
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
        let sk_opt = (!sk.is_empty()).then_some(sk.as_str());
        super::idb_range::idb_meta_write(tc, global, sk_opt, "remove", &nm, None);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    let has_more_parked = prop_arr(scope, rec, "parked").is_some_and(|p| p.length() > 0);
    if has_more_parked {
        // Keep the live `rec` in `reg_map` (reset to empty version 0) so queued
        // open/delete requests in `rec.parked` continue draining in FIFO order.
        set_prop_f64(scope, rec, "version", 0.0);
        let empty_stores = v8::Map::new(scope);
        let empty_conns = v8::Array::new(scope, 0);
        let empty_tx = v8::Array::new(scope, 0);
        set_prop(scope, rec, "stores", empty_stores.into());
        set_prop(scope, rec, "conns", empty_conns.into());
        set_prop(scope, rec, "activeTx", empty_tx.into());
        set_prop_bool(scope, rec, "upgrading", false);
    } else if let Some(reg_map) = idb_st(scope, global)
        .and_then(|a| a.get_index(scope, MAP_REGISTRY))
        .and_then(as_map)
    {
        let rk = v8_str(scope, &idb_registry_key(&sk, &nm));
        let _ = reg_map.delete(scope, rk.into());
    }
    set_prop_bool(scope, rs, "done", true);
    let undef = v8::undefined(scope);
    set_prop(scope, rs, "result", undef.into());
    if let Some(ev) = new_vc_event(scope, global, "success", old_v, None) {
        idb_fire(scope, req, ev);
    }
    super::idb_range::idb_drain_next(scope, rec);
});

webidl_cb!(fn cb_fa_delete_db(scope, global, args, mut rv) -> Option<()> {
    if !factory_gate(scope, global, args.this().into()) {
        return None;
    }
    if !idb_argc(scope, args.length(), 1, "deleteDatabase", "IDBFactory") {
        return None;
    }
    let nm = js_to_string(scope, args.get(0))?;
    let sk = idb_factory_storage_key(scope, global, args.this());
    let nul = v8::null(scope);
    let req = idb_new_req(scope, global, "IDBOpenDBRequest", nul.into(), None)?;
    let ctx = v8::Array::new(scope, 6);
    let nv = v8_str(scope, &nm);
    ctx.set_index(scope, 0, nv.into());
    ctx.set_index(scope, 1, req.into());
    ctx.set_index(scope, 2, v8::Boolean::new(scope, false).into());
    ctx.set_index(scope, 3, v8::Number::new(scope, 0.0).into());
    ctx.set_index(scope, 4, v8::Boolean::new(scope, false).into());
    let sk_v = v8_str(scope, &sk);
    ctx.set_index(scope, 5, sk_v.into());
    enqueue_task(scope, global, cb_fa_delete_mt, ctx.into());
    rv.set(req.into());
});

webidl_cb!(fn cb_fa_databases(scope, global, args, mut rv) {
    if !idb_has(scope, WM_FA, args.this().into()) {
        if let Some(res) = v8::PromiseResolver::new(scope) {
            let msg = v8_str(scope, "Illegal invocation");
            let err = v8::Exception::type_error(scope, msg);
            let _ = res.reject(scope, err);
            rv.set(res.get_promise(scope).into());
        }
        return;
    }
    let sk = idb_factory_storage_key(scope, global, args.this());
    let out = v8::Array::new(scope, 0);
    {
        v8::tc_scope!(let tc, scope);
        let sk_opt = (!sk.is_empty()).then_some(sk.as_str());
        if let Some(entries) = super::idb_range::idb_meta_read_all(tc, global, sk_opt)
            && let Some(keys) =
                entries.get_own_property_names(tc, v8::GetPropertyNamesArgs::default())
            {
                let mut idx = 0u32;
                for i in 0..keys.length() {
                    if let Some(kv) = keys.get_index(tc, i).filter(|v| v.is_string()) {
                        let nm = kv.to_rust_string_lossy(tc);
                        let mut ver = 0.0;
                        if let Some(raw) = entries.get(tc, kv).and_then(as_str)
                            && let Some(parsed) = v8::json::parse(tc, raw).and_then(as_obj) {
                                ver = prop_f64(tc, parsed, "v")
                                    .filter(|n| n.is_finite() && *n >= 0.0)
                                    .map(|n| n.trunc())
                                    .unwrap_or(0.0);
                            }
                        if tc.has_caught() {
                            diting_runtime::tc_reset_safe!(tc);
                        }
                        let entry = v8::Object::new(tc);
                        set_prop_str(tc, entry, "name", &nm);
                        set_prop_f64(tc, entry, "version", ver);
                        out.set_index(tc, idx, entry.into());
                        idx += 1;
                    }
                }
            }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let p = res.get_promise(scope);
        res.resolve(scope, out.into());
        rv.set(p.into());
    }
});

webidl_cb!(fn cb_fa_cmp(scope, global, args, mut rv) {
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
});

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

        if let Some(factory) = mint_proto_obj(scope, global, "IDBFactory") {
            let tru = v8::Boolean::new(scope, true);
            idb_set(scope, WM_FA, factory, tru.into());
            set_prop(scope, global, "indexedDB", factory.into());
        }
    }
}
