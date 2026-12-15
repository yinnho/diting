//! Phase D1p: Native `IDBCursor`, `IDBCursorWithValue`, and store/index row & query helpers.

use std::collections::HashSet;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::idb_keys_d1p::{
    cb_idb_illegal_ctor, def_pub_method, idb_argc, idb_brand, idb_clone_key, idb_cmp, idb_enc,
    idb_enum, idb_extract, idb_extract_checked, idb_valid_key, idb_valid_key_checked, idb_wm,
    inherit_iface, mint_proto_obj, throw_idb_err, throw_idb_ex, throw_type_err, IDB_DIRS,
    IDB_KEYERR, WM_CU, WM_KR, WM_RQ, WM_TX,
};
use super::idb_range_d1p::{idb_clone, idb_in_range, idb_to_range};
use super::idb_tx_d1p::{idb_new_req, idb_queue, idb_snap};
use super::value_families::{build_iface, seal_iface};

pub(crate) fn idb_cursor_external_refs() -> [RawCb; 9] {
    [
        cb_idb_cursor_step_mt,
        cb_idb_cursor_update_prod,
        cb_idb_cursor_delete_prod,
        cb_cu_get,
        cb_cu_advance,
        cb_cu_continue,
        cb_cu_continue_pk,
        cb_cu_update,
        cb_cu_delete,
    ]
}

const IDB_BUSY: &str = "The cursor is being iterated or has iterated past its end.";
// ============================================================================
// Store & index data helpers
// ============================================================================

pub(super) fn idb_rows<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    srec: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut rows = Vec::new();
    let Some(data) = get_prop(scope, srec, "data").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return rows;
    };
    let arr = data.as_array(scope);
    let mut i = 0;
    while i + 1 < arr.length() {
        if let Some(r) = arr
            .get_index(scope, i + 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            rows.push(r);
        }
        i += 2;
    }
    rows.sort_by(|a, b| {
        let ka = get_prop(scope, *a, "key").unwrap_or_else(|| v8::undefined(scope).into());
        let kb = get_prop(scope, *b, "key").unwrap_or_else(|| v8::undefined(scope).into());
        match idb_cmp(scope, ka, kb) {
            x if x < 0 => std::cmp::Ordering::Less,
            x if x > 0 => std::cmp::Ordering::Greater,
            _ => std::cmp::Ordering::Equal,
        }
    });
    rows
}

pub(super) fn idb_idx_keys<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    irec: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
) -> Vec<Local<'s, v8::Value>> {
    let Some(kp) = get_prop(scope, irec, "keyPath") else {
        return Vec::new();
    };
    let Some(k) = idb_extract(scope, global, kp, value) else {
        return Vec::new();
    };
    let multi = get_prop(scope, irec, "multiEntry").is_some_and(|v| v.boolean_value(scope));
    if multi {
        if let Ok(arr) = Local::<v8::Array>::try_from(k) {
            const MAX_DENSE_MULTI: u32 = 65_536;
            let mut seen_enc = HashSet::new();
            let mut out = Vec::new();
            let len = arr.length();
            if len <= MAX_DENSE_MULTI {
                for i in 0..len {
                    if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                        break;
                    }
                    if let Some(x) = arr.get_index(scope, i) {
                        let mut vs = Vec::new();
                        if idb_valid_key(scope, x, &mut vs) {
                            let e = idb_enc(scope, x);
                            if seen_enc.insert(e) {
                                out.push(x);
                            }
                        }
                    }
                }
            } else if let Some(names) = arr.get_own_property_names(scope, Default::default()) {
                let mut idxs = Vec::new();
                for i in 0..names.length().min(MAX_DENSE_MULTI) {
                    if let Some(idx) = names
                        .get_index(scope, i)
                        .and_then(|v| {
                            super::v8_util::parse_array_index(&v.to_rust_string_lossy(scope))
                        })
                        .filter(|&idx| idx < len)
                    {
                        idxs.push(idx);
                    }
                }
                idxs.sort_unstable();
                for idx in idxs {
                    if scope.is_execution_terminating() {
                        break;
                    }
                    if let Some(x) = arr.get_index(scope, idx) {
                        let mut vs = Vec::new();
                        if idb_valid_key(scope, x, &mut vs) {
                            let e = idb_enc(scope, x);
                            if seen_enc.insert(e) {
                                out.push(x);
                            }
                        }
                    }
                }
            }
            return out;
        }
    }
    let mut vs = Vec::new();
    if idb_valid_key(scope, k, &mut vs) {
        vec![k]
    } else {
        Vec::new()
    }
}

pub(super) fn idb_idx_rows<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    srec: Local<'_, v8::Object>,
    irec: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    let Some(data) = get_prop(scope, srec, "data").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return out;
    };
    let arr = data.as_array(scope);
    let mut i = 0;
    while i + 1 < arr.length() {
        if let Some(row) = arr
            .get_index(scope, i + 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let pk = get_prop(scope, row, "key").unwrap_or_else(|| v8::undefined(scope).into());
            let val = get_prop(scope, row, "value").unwrap_or_else(|| v8::undefined(scope).into());
            for ik in idb_idx_keys(scope, global, irec, val) {
                let item = v8::Object::new(scope);
                set_prop(scope, item, "key", ik);
                set_prop(scope, item, "pk", pk);
                set_prop(scope, item, "value", val);
                out.push(item);
            }
        }
        i += 2;
    }
    out.sort_by(|a, b| {
        let ka = get_prop(scope, *a, "key").unwrap_or_else(|| v8::undefined(scope).into());
        let kb = get_prop(scope, *b, "key").unwrap_or_else(|| v8::undefined(scope).into());
        let mut c = idb_cmp(scope, ka, kb);
        if c == 0 {
            let pa = get_prop(scope, *a, "pk").unwrap_or_else(|| v8::undefined(scope).into());
            let pb = get_prop(scope, *b, "pk").unwrap_or_else(|| v8::undefined(scope).into());
            c = idb_cmp(scope, pa, pb);
        }
        match c {
            x if x < 0 => std::cmp::Ordering::Less,
            x if x > 0 => std::cmp::Ordering::Greater,
            _ => std::cmp::Ordering::Equal,
        }
    });
    out
}

pub(super) fn idb_check_unique<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    srec: Local<'_, v8::Object>,
    row_val: Local<'s, v8::Value>,
    pk_enc: &str,
) -> Option<String> {
    let (Some(ixs), Some(data)) = (
        get_prop(scope, srec, "indexes").and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        get_prop(scope, srec, "data").and_then(|v| Local::<v8::Map>::try_from(v).ok()),
    ) else {
        return None;
    };
    let ix_arr = ixs.as_array(scope);
    let d_arr = data.as_array(scope);
    let mut i = 0;
    while i + 1 < ix_arr.length() {
        if let Some(irec) = ix_arr
            .get_index(scope, i + 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if get_prop(scope, irec, "unique").is_some_and(|v| v.boolean_value(scope)) {
                let mine = idb_idx_keys(scope, global, irec, row_val);
                if !mine.is_empty() {
                    let enc_set: HashSet<String> =
                        mine.into_iter().map(|k| idb_enc(scope, k)).collect();
                    let mut j = 0;
                    while j + 1 < d_arr.length() {
                        if let (Some(ek), Some(other)) = (
                            d_arr.get_index(scope, j),
                            d_arr
                                .get_index(scope, j + 1)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                        ) {
                            if ek.to_rust_string_lossy(scope) != pk_enc {
                                let oval = get_prop(scope, other, "value")
                                    .unwrap_or_else(|| v8::undefined(scope).into());
                                for ok in idb_idx_keys(scope, global, irec, oval) {
                                    if enc_set.contains(&idb_enc(scope, ok)) {
                                        let iname = get_prop(scope, irec, "name")
                                            .map(|v| v.to_rust_string_lossy(scope))
                                            .unwrap_or_default();
                                        return Some(format!(
                                            "Unable to add key to index '{iname}': at least one key does not satisfy the uniqueness requirements."
                                        ));
                                    }
                                }
                            }
                        }
                        j += 2;
                    }
                }
            }
        }
        i += 2;
    }
    None
}

pub(super) fn idb_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rows: Vec<Local<'s, v8::Object>>,
    range: Option<Local<'_, v8::Object>>,
    dir: &str,
) -> Vec<Local<'s, v8::Object>> {
    let mut list: Vec<Local<'s, v8::Object>> = if range.is_some() {
        rows.into_iter()
            .filter(|r| {
                let k = get_prop(scope, *r, "key").unwrap_or_else(|| v8::undefined(scope).into());
                idb_in_range(scope, global, range, k)
            })
            .collect()
    } else {
        rows
    };
    if dir == "nextunique" || dir == "prevunique" {
        let mut keep: Vec<Local<'s, v8::Object>> = Vec::new();
        for r in list {
            let same = keep.last().is_some_and(|prev| {
                let pk =
                    get_prop(scope, *prev, "key").unwrap_or_else(|| v8::undefined(scope).into());
                let rk = get_prop(scope, r, "key").unwrap_or_else(|| v8::undefined(scope).into());
                idb_cmp(scope, pk, rk) == 0
            });
            if !same {
                keep.push(r);
            }
        }
        list = keep;
    }
    if dir == "prev" || dir == "prevunique" {
        list.reverse();
    }
    list
}

pub(super) fn idb_query_args<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    a0: Local<'s, v8::Value>,
    a1: Local<'s, v8::Value>,
    meth: &str,
    iface: &str,
) -> Option<(Option<Local<'s, v8::Object>>, usize, String)> {
    let prefix = format!("Failed to execute '{meth}' on '{iface}'");
    let mut query = a0;
    let mut n_opt: Option<u32> = None;
    let mut dir = "next".to_string();

    let is_kr = Local::<v8::Object>::try_from(a0)
        .ok()
        .and_then(|o| idb_wm(scope, global, WM_KR).and_then(|wm| wm_get(scope, wm, o.into())))
        .is_some_and(|v| !v.is_undefined());
    let is_opts = !a0.is_null_or_undefined()
        && a0.is_object()
        && !is_kr
        && !a0.is_date()
        && !a0.is_array()
        && !a0.is_array_buffer()
        && !a0.is_array_buffer_view();

    if is_opts {
        let opts = Local::<v8::Object>::try_from(a0).ok()?;
        let cv = get_prop(scope, opts, "count")?;
        if !cv.is_undefined() {
            n_opt = Some(super::convert::enforce_range_unsigned_long(
                scope, cv, &prefix,
            )?);
        }
        let dv = get_prop(scope, opts, "direction")?;
        if !dv.is_undefined() {
            let ctx = format!(
                "{prefix}: Failed to read the 'direction' property from 'IDBGetAllOptions': "
            );
            dir = idb_enum(scope, dv, &IDB_DIRS, "IDBCursorDirection", &ctx)?;
        }
        query = get_prop(scope, opts, "query")?;
    } else if !a1.is_undefined() {
        n_opt = Some(super::convert::enforce_range_unsigned_long(
            scope, a1, &prefix,
        )?);
    }

    let range = idb_to_range(scope, global, query, meth, iface, false).ok()?;
    let n = match n_opt {
        None | Some(0) => usize::MAX,
        Some(u) => u as usize,
    };
    Some((range, n, dir))
}

// ============================================================================
// Cursors (`IDBCursor` & `IDBCursorWithValue`)
// ============================================================================

fn cursor_source_deleted(scope: &mut v8::PinScope<'_, '_>, cs: Local<'_, v8::Object>) -> bool {
    let os_del = get_prop(scope, cs, "os")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|o| get_prop(scope, o, "deleted").is_some_and(|v| v.boolean_value(scope)));
    if os_del {
        return true;
    }
    get_prop(scope, cs, "ix")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|x| get_prop(scope, x, "deleted").is_some_and(|v| v.boolean_value(scope)))
}

// Producer callback run inside `idb_queue` (strict FIFO transaction ordering +
// `waitQ` lock support). Evaluates live rows against `(posKey, posPk)` and
// optional `(targetKey, targetPk)` + `count`.
unsafe extern "C" fn cb_idb_cursor_step_mt(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(cs) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let count = ctx
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(1)
        .max(1) as usize;
    let tkey = ctx.get_index(scope, 2).filter(|v| !v.is_undefined());
    let tpk = ctx.get_index(scope, 3).filter(|v| !v.is_undefined());

    let global = scope.get_current_context().global(scope);
    let fls = v8::Boolean::new(scope, false);
    let tru = v8::Boolean::new(scope, true);
    set_prop(scope, cs, "pending", fls.into());

    let Some(srec) =
        get_prop(scope, cs, "srec").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set_null();
        return;
    };
    let is_index = get_prop(scope, cs, "isIndex").is_some_and(|v| v.boolean_value(scope));
    let irec_opt = get_prop(scope, cs, "irec")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let range_opt = get_prop(scope, cs, "range")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let dir = get_prop(scope, cs, "dir")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "next".to_string());
    let rev = dir == "prev" || dir == "prevunique";
    let unique = dir == "nextunique" || dir == "prevunique";

    let raw = if is_index {
        let Some(irec) = irec_opt else {
            rv.set_null();
            return;
        };
        idb_idx_rows(scope, global, srec, irec)
    } else {
        idb_rows(scope, srec)
    };
    let list = idb_list(scope, global, raw, range_opt, &dir);

    let pos_key = get_prop(scope, cs, "posKey").filter(|v| !v.is_undefined());
    let pos_pk = get_prop(scope, cs, "posPk").filter(|v| !v.is_undefined());

    let mut matched = 0usize;
    let mut chosen: Option<Local<v8::Object>> = None;
    for row in list {
        let rk = get_prop(scope, row, "key").unwrap_or_else(|| v8::undefined(scope).into());
        let rpk = get_prop(scope, row, "pk")
            .filter(|v| !v.is_undefined())
            .unwrap_or(rk);
        if let Some(pk_prev) = pos_key {
            let c = idb_cmp(scope, rk, pk_prev);
            let after_pos = if unique || !is_index {
                if rev {
                    c < 0
                } else {
                    c > 0
                }
            } else {
                let cp = if c != 0 {
                    c
                } else if let Some(pp) = pos_pk {
                    idb_cmp(scope, rpk, pp)
                } else {
                    0
                };
                if rev {
                    cp < 0
                } else {
                    cp > 0
                }
            };
            if !after_pos {
                continue;
            }
        }
        if let Some(tk) = tkey {
            let c = idb_cmp(scope, rk, tk);
            let meets_target = if let Some(tp) = tpk {
                let cp = if c != 0 { c } else { idb_cmp(scope, rpk, tp) };
                if rev {
                    cp <= 0
                } else {
                    cp >= 0
                }
            } else if rev {
                c <= 0
            } else {
                c >= 0
            };
            if !meets_target {
                continue;
            }
        }
        matched += 1;
        if matched == count {
            chosen = Some(row);
            break;
        }
    }

    let Some(row) = chosen else {
        let undef = v8::undefined(scope);
        set_prop(scope, cs, "got", fls.into());
        set_prop(scope, cs, "key", undef.into());
        set_prop(scope, cs, "pk", undef.into());
        set_prop(scope, cs, "value", undef.into());
        rv.set_null();
        return;
    };

    let rkey = get_prop(scope, row, "key").unwrap_or_else(|| v8::undefined(scope).into());
    let rpk = get_prop(scope, row, "pk")
        .filter(|v| !v.is_undefined())
        .unwrap_or(rkey);
    let ck = idb_clone_key(scope, rkey);
    let cpk = idb_clone_key(scope, rpk);
    set_prop(scope, cs, "posKey", ck);
    set_prop(scope, cs, "posPk", cpk);
    set_prop(scope, cs, "key", ck);
    set_prop(scope, cs, "pk", cpk);

    let key_only = get_prop(scope, cs, "keyOnly").is_some_and(|v| v.boolean_value(scope));
    let val_v: Local<v8::Value> = if key_only {
        v8::undefined(scope).into()
    } else {
        let raw_val = get_prop(scope, row, "value").unwrap_or_else(|| v8::undefined(scope).into());
        v8::tc_scope!(let tc, scope);
        call_global(tc, global, "structuredClone", &[raw_val])
            .unwrap_or_else(|| v8::undefined(tc).into())
    };
    set_prop(scope, cs, "value", val_v);

    let cur_inst = match get_prop(scope, cs, "cur")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(c) => c,
        None => {
            let cname = if key_only {
                "IDBCursor"
            } else {
                "IDBCursorWithValue"
            };
            let Some(c) = mint_proto_obj(scope, global, cname) else {
                rv.set_null();
                return;
            };
            if let Some(wm) = idb_wm(scope, global, WM_CU) {
                wm_set(scope, wm, c.into(), cs.into());
            }
            set_prop(scope, cs, "cur", c.into());
            c
        }
    };
    set_prop(scope, cs, "got", tru.into());
    rv.set(cur_inst.into());
}

fn idb_cursor_step(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cs: Local<'_, v8::Object>,
    count: u32,
    tkey: Option<Local<'_, v8::Value>>,
    tpk: Option<Local<'_, v8::Value>>,
) {
    let Some(req) = get_prop(scope, cs, "req").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let fls = v8::Boolean::new(scope, false);
    let tru = v8::Boolean::new(scope, true);
    set_prop(scope, cs, "got", fls.into());
    set_prop(scope, cs, "pending", tru.into());
    if let Some(rs) = idb_wm(scope, global, WM_RQ)
        .and_then(|wm| wm_get(scope, wm, req.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_prop(scope, rs, "done", fls.into());
    }
    let ctx = v8::Array::new(scope, 4);
    let cv = v8::Integer::new_from_unsigned(scope, count.max(1));
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    ctx.set_index(scope, 0, cs.into());
    ctx.set_index(scope, 1, cv.into());
    ctx.set_index(scope, 2, tkey.unwrap_or(undef));
    ctx.set_index(scope, 3, tpk.unwrap_or(undef));
    if let Some(pf) = v8::Function::builder_raw(cb_idb_cursor_step_mt)
        .data(ctx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        idb_queue(scope, global, req, pf);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn idb_open_cursor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    source: Local<'_, v8::Object>,
    tx: Local<'_, v8::Object>,
    range: Option<Local<'_, v8::Object>>,
    dir: &str,
    key_only: bool,
    srec: Local<'_, v8::Object>,
    irec: Option<Local<'_, v8::Object>>,
    os_bag: Local<'_, v8::Object>,
    ix_bag: Option<Local<'_, v8::Object>>,
) -> Option<Local<'s, v8::Object>> {
    let req = idb_new_req(scope, global, "IDBRequest", source.into(), Some(tx))?;
    let cs = v8::Object::new(scope);
    let dv = v8_str(scope, dir);
    let ko = v8::Boolean::new(scope, key_only);
    let ii = v8::Boolean::new(scope, irec.is_some());
    let fls = v8::Boolean::new(scope, false);
    let undef = v8::undefined(scope);
    let nul = v8::null(scope);

    set_prop(scope, cs, "req", req.into());
    set_prop(scope, cs, "tx", tx.into());
    set_prop(scope, cs, "source", source.into());
    set_prop(
        scope,
        cs,
        "range",
        range.map(Into::into).unwrap_or_else(|| nul.into()),
    );
    set_prop(scope, cs, "dir", dv.into());
    set_prop(scope, cs, "keyOnly", ko.into());
    set_prop(scope, cs, "srec", srec.into());
    set_prop(
        scope,
        cs,
        "irec",
        irec.map(Into::into).unwrap_or_else(|| nul.into()),
    );
    set_prop(scope, cs, "os", os_bag.into());
    set_prop(
        scope,
        cs,
        "ix",
        ix_bag.map(Into::into).unwrap_or_else(|| nul.into()),
    );
    set_prop(scope, cs, "isIndex", ii.into());
    set_prop(scope, cs, "posKey", undef.into());
    set_prop(scope, cs, "posPk", undef.into());
    set_prop(scope, cs, "got", fls.into());
    set_prop(scope, cs, "pending", fls.into());
    set_prop(scope, cs, "key", undef.into());
    set_prop(scope, cs, "pk", undef.into());
    set_prop(scope, cs, "value", undef.into());
    set_prop(scope, cs, "cur", nul.into());

    idb_cursor_step(scope, global, cs, 1, None, None);
    Some(req)
}

fn idb_cursor_gate<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    self_val: Local<'_, v8::Value>,
    meth: &str,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let cs = idb_brand(scope, global, WM_CU, self_val)?;
    let tx = get_prop(scope, cs, "tx").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let t = idb_wm(scope, global, WM_TX)
        .and_then(|wm| wm_get(scope, wm, tx.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if get_prop(scope, t, "done").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "aborted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, t, "committing").is_some_and(|v| v.boolean_value(scope))
    {
        throw_idb_ex(
            scope,
            global,
            "TransactionInactiveError",
            meth,
            "IDBCursor",
            "The transaction has finished.",
        );
        return None;
    }
    Some((cs, t))
}

unsafe extern "C" fn cb_cu_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let idx = args.data().int32_value(scope).unwrap_or(0);
    let Some(cs) = idb_brand(scope, global, WM_CU, args.this().into()) else {
        return;
    };
    if idx == 5 && get_prop(scope, cs, "keyOnly").is_some_and(|v| v.boolean_value(scope)) {
        throw_type_err(scope, "Illegal invocation");
        return;
    }
    let prop = match idx {
        0 => "source",
        1 => "dir",
        2 => "key",
        3 => "pk",
        4 => "req",
        _ => "value",
    };
    if let Some(v) = get_prop(scope, cs, prop) {
        rv.set(v);
    }
}

type CursorTarget<'s> = (Option<Local<'s, v8::Value>>, Option<Local<'s, v8::Value>>);

fn validate_cursor_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cs: Local<'_, v8::Object>,
    key: Local<'s, v8::Value>,
    pkey: Local<'s, v8::Value>,
    meth: &str,
) -> Option<CursorTarget<'s>> {
    let dir = get_prop(scope, cs, "dir")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let rev = dir == "prev" || dir == "prevunique";
    let is_index = get_prop(scope, cs, "isIndex").is_some_and(|v| v.boolean_value(scope));

    if key.is_undefined() {
        return Some((None, None));
    }
    let mut seen = Vec::new();
    match idb_valid_key_checked(scope, key, &mut seen) {
        Ok(true) => {}
        Ok(false) => {
            throw_idb_ex(scope, global, "DataError", meth, "IDBCursor", IDB_KEYERR);
            return None;
        }
        Err(()) => return None,
    }
    let pk_cloned = if !pkey.is_undefined() {
        let mut seen_p = Vec::new();
        match idb_valid_key_checked(scope, pkey, &mut seen_p) {
            Ok(true) => Some(idb_clone_key(scope, pkey)),
            Ok(false) => {
                throw_idb_ex(scope, global, "DataError", meth, "IDBCursor", IDB_KEYERR);
                return None;
            }
            Err(()) => return None,
        }
    } else {
        None
    };

    let cs_key = get_prop(scope, cs, "key").unwrap_or_else(|| v8::undefined(scope).into());
    let c = idb_cmp(scope, key, cs_key);
    let bad = if is_index && pk_cloned.is_some() {
        let cs_pk = get_prop(scope, cs, "pk").unwrap_or_else(|| v8::undefined(scope).into());
        let cp = if c != 0 {
            c
        } else {
            idb_cmp(scope, pkey, cs_pk)
        };
        if rev {
            cp >= 0
        } else {
            cp <= 0
        }
    } else if rev {
        c >= 0
    } else {
        c <= 0
    };
    if bad {
        throw_idb_ex(
            scope,
            global,
            "DataError",
            meth,
            "IDBCursor",
            "The parameter is less than or equal to this cursor's position.",
        );
        return None;
    }
    Some((Some(idb_clone_key(scope, key)), pk_cloned))
}

unsafe extern "C" fn cb_cu_advance(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !idb_argc(scope, args.length(), 1, "advance", "IDBCursor") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    if idb_brand(scope, global, WM_CU, args.this().into()).is_none() {
        return;
    }
    let Some(n) = super::convert::enforce_range_unsigned_long(
        scope,
        args.get(0),
        "Failed to execute 'advance' on 'IDBCursor'",
    ) else {
        return;
    };
    if n == 0 {
        throw_type_err(
            scope,
            "Failed to execute 'advance' on 'IDBCursor': A count argument with value 0 (zero) was supplied, must be greater than 0.",
        );
        return;
    }
    let Some((cs, _)) = idb_cursor_gate(scope, global, args.this().into(), "advance") else {
        return;
    };
    if cursor_source_deleted(scope, cs) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "advance",
            "IDBCursor",
            "The cursor's source or effective object store has been deleted.",
        );
        return;
    }
    if !get_prop(scope, cs, "got").is_some_and(|v| v.boolean_value(scope)) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "advance",
            "IDBCursor",
            IDB_BUSY,
        );
        return;
    }
    idb_cursor_step(scope, global, cs, n, None, None);
}

unsafe extern "C" fn cb_cu_continue(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((cs, _)) = idb_cursor_gate(scope, global, args.this().into(), "continue") else {
        return;
    };
    if cursor_source_deleted(scope, cs) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "continue",
            "IDBCursor",
            "The cursor's source or effective object store has been deleted.",
        );
        return;
    }
    if !get_prop(scope, cs, "got").is_some_and(|v| v.boolean_value(scope)) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "continue",
            "IDBCursor",
            IDB_BUSY,
        );
        return;
    }
    let undef = v8::undefined(scope);
    let Some((tkey, _)) =
        validate_cursor_target(scope, global, cs, args.get(0), undef.into(), "continue")
    else {
        return;
    };
    idb_cursor_step(scope, global, cs, 1, tkey, None);
}

unsafe extern "C" fn cb_cu_continue_pk(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !idb_argc(scope, args.length(), 2, "continuePrimaryKey", "IDBCursor") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some((cs, _)) = idb_cursor_gate(scope, global, args.this().into(), "continuePrimaryKey")
    else {
        return;
    };
    if cursor_source_deleted(scope, cs) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "continuePrimaryKey",
            "IDBCursor",
            "The cursor's source or effective object store has been deleted.",
        );
        return;
    }
    if !get_prop(scope, cs, "isIndex").is_some_and(|v| v.boolean_value(scope)) {
        throw_idb_ex(
            scope,
            global,
            "InvalidAccessError",
            "continuePrimaryKey",
            "IDBCursor",
            "The cursor's source is not an index.",
        );
        return;
    }
    let dir = get_prop(scope, cs, "dir")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if dir != "next" && dir != "prev" {
        throw_idb_ex(
            scope,
            global,
            "InvalidAccessError",
            "continuePrimaryKey",
            "IDBCursor",
            "The cursor's direction is not 'next' or 'prev'.",
        );
        return;
    }
    if !get_prop(scope, cs, "got").is_some_and(|v| v.boolean_value(scope)) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "continuePrimaryKey",
            "IDBCursor",
            IDB_BUSY,
        );
        return;
    }
    let key = args.get(0);
    let pk = args.get(1);
    if key.is_undefined() || pk.is_undefined() {
        throw_idb_ex(
            scope,
            global,
            "DataError",
            "continuePrimaryKey",
            "IDBCursor",
            IDB_KEYERR,
        );
        return;
    }
    let Some((tkey, tpk)) =
        validate_cursor_target(scope, global, cs, key, pk, "continuePrimaryKey")
    else {
        return;
    };
    idb_cursor_step(scope, global, cs, 1, tkey, tpk);
}

unsafe extern "C" fn cb_idb_cursor_update_prod(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(t), Some(srec), Some(pk), Some(clone)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 2),
        ctx.get_index(scope, 3),
    ) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let enc = idb_enc(scope, pk);
    if let Some(msg) = idb_check_unique(scope, global, srec, clone, &enc) {
        throw_idb_err(scope, global, "ConstraintError", &msg);
        return;
    }
    idb_snap(scope, t, srec);
    if let Some(data) =
        get_prop(scope, srec, "data").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let row = v8::Object::new(scope);
        let ck = idb_clone_key(scope, pk);
        set_prop(scope, row, "key", ck);
        set_prop(scope, row, "value", clone);
        let es = v8_str(scope, &enc);
        let _ = data.set(scope, es.into(), row.into());
    }
    rv.set(idb_clone_key(scope, pk));
}

unsafe extern "C" fn cb_cu_update(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !idb_argc(scope, args.length(), 1, "update", "IDBCursor") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some((cs, t)) = idb_cursor_gate(scope, global, args.this().into(), "update") else {
        return;
    };
    if get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "readonly") {
        throw_idb_ex(
            scope,
            global,
            "ReadOnlyError",
            "update",
            "IDBCursor",
            "The record may not be updated inside a read-only transaction.",
        );
        return;
    }
    if cursor_source_deleted(scope, cs) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "update",
            "IDBCursor",
            "The cursor's source or effective object store has been deleted.",
        );
        return;
    }
    if get_prop(scope, cs, "keyOnly").is_some_and(|v| v.boolean_value(scope)) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "update",
            "IDBCursor",
            "The cursor is a key cursor.",
        );
        return;
    }
    if !get_prop(scope, cs, "got").is_some_and(|v| v.boolean_value(scope)) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "update",
            "IDBCursor",
            IDB_BUSY,
        );
        return;
    }
    let Some(clone) = idb_clone(scope, global, args.get(0), "update", "IDBCursor") else {
        return;
    };
    let (Some(srec), Some(tx), Some(pk)) = (
        get_prop(scope, cs, "srec").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, cs, "tx").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, cs, "pk"),
    ) else {
        return;
    };
    if let Some(kp) = get_prop(scope, srec, "keyPath").filter(|v| !v.is_null_or_undefined()) {
        let Ok(k_opt) = idb_extract_checked(scope, global, kp, clone) else {
            return;
        };
        let mut seen = Vec::new();
        let valid =
            k_opt.is_some_and(|k| idb_valid_key(scope, k, &mut seen) && idb_cmp(scope, k, pk) == 0);
        if !valid {
            throw_idb_ex(
                scope,
                global,
                "DataError",
                "update",
                "IDBCursor",
                "The effective object store of this cursor uses in-line keys and evaluating the key path of the value parameter results in a different value than the cursor's effective key.",
            );
            return;
        }
    }
    let Some(req) = idb_new_req(scope, global, "IDBRequest", args.this().into(), Some(tx)) else {
        return;
    };
    let ctx = v8::Array::new(scope, 4);
    ctx.set_index(scope, 0, t.into());
    ctx.set_index(scope, 1, srec.into());
    ctx.set_index(scope, 2, pk);
    ctx.set_index(scope, 3, clone);
    if let Some(pf) = v8::Function::builder_raw(cb_idb_cursor_update_prod)
        .data(ctx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        idb_queue(scope, global, req, pf);
    }
    rv.set(req.into());
}

unsafe extern "C" fn cb_idb_cursor_delete_prod(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(t), Some(srec), Some(pk)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 2),
    ) else {
        return;
    };
    idb_snap(scope, t, srec);
    if let Some(data) =
        get_prop(scope, srec, "data").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let enc = idb_enc(scope, pk);
        let es = v8_str(scope, &enc);
        let _ = data.delete(scope, es.into());
    }
    rv.set_undefined();
}

unsafe extern "C" fn cb_cu_delete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((cs, t)) = idb_cursor_gate(scope, global, args.this().into(), "delete") else {
        return;
    };
    if get_prop(scope, t, "mode").is_some_and(|v| v.to_rust_string_lossy(scope) == "readonly") {
        throw_idb_ex(
            scope,
            global,
            "ReadOnlyError",
            "delete",
            "IDBCursor",
            "The record may not be deleted inside a read-only transaction.",
        );
        return;
    }
    if cursor_source_deleted(scope, cs) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "delete",
            "IDBCursor",
            "The cursor's source or effective object store has been deleted.",
        );
        return;
    }
    if get_prop(scope, cs, "keyOnly").is_some_and(|v| v.boolean_value(scope)) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "delete",
            "IDBCursor",
            "The cursor is a key cursor.",
        );
        return;
    }
    if !get_prop(scope, cs, "got").is_some_and(|v| v.boolean_value(scope)) {
        throw_idb_ex(
            scope,
            global,
            "InvalidStateError",
            "delete",
            "IDBCursor",
            IDB_BUSY,
        );
        return;
    }
    let (Some(srec), Some(tx), Some(pk)) = (
        get_prop(scope, cs, "srec").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, cs, "tx").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, cs, "pk"),
    ) else {
        return;
    };
    let Some(req) = idb_new_req(scope, global, "IDBRequest", args.this().into(), Some(tx)) else {
        return;
    };
    let ctx = v8::Array::new(scope, 3);
    ctx.set_index(scope, 0, t.into());
    ctx.set_index(scope, 1, srec.into());
    ctx.set_index(scope, 2, pk);
    if let Some(pf) = v8::Function::builder_raw(cb_idb_cursor_delete_prod)
        .data(ctx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        idb_queue(scope, global, req, pf);
    }
    rv.set(req.into());
}

pub(super) fn install_idb_cursors(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    // IDBCursor & IDBCursorWithValue
    if let Some((cu_ctor, cu_p)) =
        build_iface(scope, global, "IDBCursor", 0, cb_idb_illegal_ctor, None)
    {
        for (idx, prop) in [
            (0, "source"),
            (1, "direction"),
            (2, "key"),
            (3, "primaryKey"),
            (4, "request"),
        ] {
            let iv = v8::Integer::new(scope, idx);
            let gname = format!("get {prop}");
            if let Some(gf) = make_native_fn(scope, cb_cu_get, &gname, 0, Some(iv.into())) {
                def_acc_on(scope, global, cu_p, prop, gf, None);
            }
        }
        def_pub_method(scope, cu_p, "advance", 1, cb_cu_advance, None);
        def_pub_method(scope, cu_p, "continue", 0, cb_cu_continue, None);
        def_pub_method(
            scope,
            cu_p,
            "continuePrimaryKey",
            2,
            cb_cu_continue_pk,
            None,
        );
        def_pub_method(scope, cu_p, "update", 1, cb_cu_update, None);
        def_pub_method(scope, cu_p, "delete", 0, cb_cu_delete, None);
        let sym = v8::Symbol::get_to_string_tag(scope);
        let tv = v8_str(scope, "IDBCursor");
        let _ = cu_p.define_own_property(
            scope,
            sym.into(),
            tv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        seal_iface(scope, cu_ctor, cu_p);

        if let Some((cwv_ctor, cwv_p)) = build_iface(
            scope,
            global,
            "IDBCursorWithValue",
            0,
            cb_idb_illegal_ctor,
            None,
        ) {
            inherit_iface(scope, cwv_ctor, cwv_p, Some(cu_ctor));
            let five = v8::Integer::new(scope, 5);
            if let Some(gf) = make_native_fn(scope, cb_cu_get, "get value", 0, Some(five.into())) {
                def_acc_on(scope, global, cwv_p, "value", gf, None);
            }
            let tv2 = v8_str(scope, "IDBCursorWithValue");
            let _ = cwv_p.define_own_property(
                scope,
                sym.into(),
                tv2.into(),
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
            );
            seal_iface(scope, cwv_ctor, cwv_p);
        }
    }
}
