//! Native `CountQueuingStrategy`, `ByteLengthQueuingStrategy`,
//! and shared WHATWG Streams QueuingStrategy validation helpers.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_bool, idx_fn, idx_i32, idx_obj, idx_u32, priv_get_val,
    prop_fn, prop_obj, read_slot_arr, webidl_cb,
};
use v8::{self, FunctionCallbackArguments, Local, PropertyAttribute};

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::dom::dom_wrap_sel::{def_acc_data, mk_ctor};
use crate::webidl::fetch::blob_form::{call_global, get_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_qs_ctor, cb_qs_hwm, cb_qs_size_get, cb_blqs_size, cb_ws_writer_ctor, cb_ws_writer_member,
);

fn qs_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>, kind: i32) -> Local<'s, v8::Private> {
    let name = if kind == 0 {
        "diting:cqs_hwm"
    } else {
        "diting:blqs_hwm"
    };
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
}

webidl_cb!(fn cb_blqs_size(scope, args, mut rv) -> Option<()> {
    let chunk = args.get(0);
    if chunk.is_null_or_undefined() {
        throw_type_error(
            scope,
            "Cannot read properties of undefined (reading 'byteLength')",
        );
        return None;
    }
    let obj = chunk.to_object(scope)?;
    rv_opt(&mut rv, get_prop(scope, obj, "byteLength"));
});

webidl_cb!(fn cb_qs_ctor(scope, args, mut rv) -> Option<()> {
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let name = if kind == 0 {
        "CountQueuingStrategy"
    } else {
        "ByteLengthQueuingStrategy"
    };
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct '{name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."
            ),
        );
        return None;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            &format!("Failed to construct '{name}': 1 argument required, but only 0 present."),
        );
        return None;
    }
    let init = args.get(0);
    if init.is_null_or_undefined() || (!init.is_object() && !init.is_function()) {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct '{name}': The provided value is not of type 'QueuingStrategyInit'."
            ),
        );
        return None;
    }
    let init_obj = as_obj(init)?;
    let hk = v8_str(scope, "highWaterMark");
    let hv = init_obj.get(scope, hk.into())?;
    if hv.is_undefined() {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct '{name}': Failed to read the 'highWaterMark' property from 'QueuingStrategyInit': Required member is undefined."
            ),
        );
        return None;
    }
    let num = hv.to_number(scope)?;
    let pk = qs_priv_key(scope, kind);
    let _ = args.this().set_private(scope, pk, num.into());
    rv.set(args.this().into());
});

webidl_cb!(fn cb_qs_hwm(scope, args, mut rv) {
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let pk = qs_priv_key(scope, kind);
    let Some(v) = args
        .this()
        .get_private(scope, pk)
        .filter(|v| !v.is_undefined())
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    rv.set(v);
});

webidl_cb!(fn cb_qs_size_get(scope, args, mut rv) {
    let data = args.data();
    if let Some(arr) = as_arr(data) {
        let kind = idx_i32(scope, arr, 0).unwrap_or(0);
        let pk = qs_priv_key(scope, kind);
        if args
            .this()
            .get_private(scope, pk)
            .is_none_or(|v| v.is_undefined())
        {
            throw_type_error(scope, "Illegal invocation");
            return;
        }
        rv_opt(&mut rv, arr.get_index(scope, 1));
        return;
    }
    let packed = data.int32_value(scope).unwrap_or(0);
    let (qs_slot, kind) = (packed >> 1, packed & 1);
    let pk = qs_priv_key(scope, kind);
    if args
        .this()
        .get_private(scope, pk)
        .is_none_or(|v| v.is_undefined())
    {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let global = scope.get_current_context().global(scope);
    rv_opt(&mut rv, read_slot_arr(scope, global, qs_slot).and_then(|arr| arr.get_index(scope, kind as u32)));
});

pub(crate) fn install_queuing_strategies_on(
    scope: &mut v8::PinScope<'_, '_>,
    host_global: Local<'_, v8::Object>,
    target_global: Local<'_, v8::Object>,
) {
    let _cb_d_0: v8::Local<v8::Value> = v8::Number::new(scope, 1.0).into();
    let Some(cqs_size) = make_native_fn(
        scope,
        crate::webidl::core::v8_util::cb_ret_data,
        "size",
        0,
        Some(_cb_d_0),
    ) else {
        return;
    };
    let Some(blqs_size) = make_native_fn(scope, cb_blqs_size, "size", 1, None) else {
        return;
    };
    let is_host = target_global.strict_equals(host_global.into());
    let qs_slot = if is_host {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, cqs_size.into());
        pair.set_index(scope, 1, blqs_size.into());
        Some(alloc_patch_slot(scope, host_global, pair.into()))
    } else {
        None
    };

    for (name, kind, size_fn) in [
        ("CountQueuingStrategy", 0i32, cqs_size),
        ("ByteLengthQueuingStrategy", 1i32, blqs_size),
    ] {
        let k = v8_str(scope, name);
        if target_global
            .has_own_property(scope, k.into())
            .unwrap_or(false)
        {
            continue;
        }
        let kind_v: Local<v8::Value> = v8::Integer::new(scope, kind).into();
        let ctor = mk_ctor(scope, cb_qs_ctor, name, 1, kind_v);
        let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
        def_acc_data(scope, proto, "highWaterMark", cb_qs_hwm, None, Some(kind_v));
        let size_data: Local<v8::Value> = if let Some(slot) = qs_slot {
            v8::Integer::new(scope, (slot << 1) | kind).into()
        } else {
            let arr = v8::Array::new(scope, 2);
            arr.set_index(scope, 0, kind_v);
            arr.set_index(scope, 1, size_fn.into());
            arr.into()
        };
        def_acc_data(scope, proto, "size", cb_qs_size_get, None, Some(size_data));
        let tag_sym = v8::Symbol::get_to_string_tag(scope);
        let tag_val = v8_str(scope, name);
        let _ = proto.define_own_property(
            scope,
            tag_sym.into(),
            tag_val.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        let _ = target_global.define_own_property(
            scope,
            k.into(),
            ctor.into(),
            PropertyAttribute::DONT_ENUM,
        );
        seal_ctor_proto(scope, target_global, ctor.into());
        let _ = call_global(scope, host_global, "_markNativeProto", &[proto.into()]);
    }
}

/// Seal `ctor.prototype` as `{ writable: false, enumerable: false, configurable: false }` per WebIDL.
pub(crate) fn seal_ctor_proto(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctor: Local<'_, v8::Object>,
) {
    let Some(proto) = get_prop(scope, ctor, "prototype") else {
        return;
    };
    let Some(oc) = prop_obj(scope, global, "Object") else {
        return;
    };
    let desc = v8::Object::new(scope);
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    crate::webidl::fetch::blob_form::set_prop(scope, desc, "value", proto);
    crate::webidl::fetch::blob_form::set_prop(scope, desc, "writable", fv);
    crate::webidl::fetch::blob_form::set_prop(scope, desc, "enumerable", fv);
    crate::webidl::fetch::blob_form::set_prop(scope, desc, "configurable", fv);
    let pk = v8_str(scope, "prototype");
    v8::tc_scope!(let tc, scope);
    let _ = crate::webidl::fetch::blob_form::call_method(
        tc,
        oc,
        "defineProperty",
        &[ctor.into(), pk.into(), desc.into()],
    );
}

/// Convert a WebIDL `QueuingStrategy` dictionary (IDL layer ONLY: reads
/// `highWaterMark` as unrestricted double and `size` as optional callable,
/// without range-checking `highWaterMark` yet so callers can resolve the
/// stream `type` default first and preserve spec validation order).
pub(crate) fn convert_queuing_strategy_idl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw_strat: Local<'s, v8::Value>,
    ctor_name: &str,
    param_num: u8,
) -> Option<(Option<f64>, Option<Local<'s, v8::Function>>)> {
    if raw_strat.is_null_or_undefined() {
        return Some((None, None));
    }
    if !raw_strat.is_object() && !raw_strat.is_function() {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct '{ctor_name}': parameter {param_num} is not of type 'QueuingStrategy'."
            ),
        );
        return None;
    }
    let strat_obj = as_obj(raw_strat)?;
    let hk = v8_str(scope, "highWaterMark");
    let hv = strat_obj.get(scope, hk.into())?;
    let hwm_opt = if hv.is_undefined() {
        None
    } else {
        Some(hv.to_number(scope)?.value())
    };
    let sk = v8_str(scope, "size");
    let sv = strat_obj.get(scope, sk.into())?;
    let size_opt = if sv.is_undefined() {
        None
    } else if let Some(f) = as_fn(sv) {
        Some(f)
    } else {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct '{ctor_name}': Failed to read the 'size' property from 'QueuingStrategy': The provided value is not a function."
            ),
        );
        return None;
    };
    Some((hwm_opt, size_opt))
}

/// WHATWG Streams `ExtractHighWaterMark`: throws `RangeError` if `NaN` or `< 0`.
pub(crate) fn extract_high_water_mark(
    scope: &mut v8::PinScope<'_, '_>,
    hwm_opt: Option<f64>,
    default_hwm: f64,
) -> Option<f64> {
    let hwm = hwm_opt.unwrap_or(default_hwm);
    if hwm.is_nan() || hwm < 0.0 {
        let msg = v8_str(
            scope,
            "A queuing strategy's highWaterMark property must be a non-negative number.",
        );
        let err = v8::Exception::range_error(scope, msg);
        scope.throw_exception(err);
        return None;
    }
    Some(hwm)
}

/// Call a queuing strategy's `size(chunk)` function and validate per
/// WHATWG Streams `ValidateAndNormalizeHighWaterMark` / `EnqueueValueWithSize`.
pub(crate) fn compute_chunk_size<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    size_fn: Option<Local<'_, v8::Function>>,
    chunk: Local<'s, v8::Value>,
) -> Result<f64, Local<'s, v8::Value>> {
    let Some(sfn) = size_fn else {
        return Ok(1.0);
    };
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let (res, caught) = {
        v8::tc_scope!(let tc, scope);
        let sv = sfn.call(tc, undef, &[chunk]);
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            (None, ex)
        } else if let Some(v) = sv {
            let nv = v.to_number(tc);
            if tc.has_caught() {
                let ex = tc.exception();
                tc.reset();
                (None, ex)
            } else {
                (nv.map(|n| n.value()), None)
            }
        } else {
            (Some(f64::NAN), None)
        }
    };
    if let Some(ex) = caught {
        return Err(ex);
    }
    let sz = res.unwrap_or(f64::NAN);
    if sz.is_nan() || !sz.is_finite() || sz < 0.0 {
        let msg = v8_str(
            scope,
            "A queuing strategy's size function must return a finite, non-negative number.",
        );
        return Err(v8::Exception::range_error(scope, msg));
    }
    Ok(sz)
}

/// Create an own data property without invoking setters on `Object.prototype`.
pub(crate) fn def_data_prop(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, key);
    let _ = obj.create_data_property(scope, k.into(), val);
}

/// Create a fresh null-prototype JS object so `Object.prototype` traps are never hit.
pub(crate) fn null_proto_obj<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Object> {
    let nv: Local<v8::Value> = v8::null(scope).into();
    v8::Object::with_prototype_and_properties(scope, nv, &[], &[])
}

/// Resolve a value into a native `v8::Promise` without touching `Promise.resolve`
/// or `Promise.prototype.then`.
pub(crate) fn p_to_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Promise>> {
    if let Some(v) = val {
        if let Ok(pr) = Local::<v8::Promise>::try_from(v) {
            return Some(pr);
        }
    }
    let resolver = v8::PromiseResolver::new(scope)?;
    let v = val.unwrap_or_else(|| v8::undefined(scope).into());
    let _ = resolver.resolve(scope, v);
    Some(resolver.get_promise(scope))
}

/// Create a rejected native `v8::Promise` without touching `global.Promise`.
pub(crate) fn p_reject_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    err: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Promise>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let _ = resolver.reject(scope, err);
    Some(resolver.get_promise(scope))
}

/// Attach fulfill/reject handlers via native `v8::Promise::then2` (monkeypatch-safe).
pub(crate) fn p_then2<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Option<Local<'s, v8::Value>>,
    on_ok: Local<'s, v8::Function>,
    on_err: Local<'s, v8::Function>,
) -> Option<Local<'s, v8::Promise>> {
    let pr = p_to_promise(scope, val)?;
    pr.then2(scope, on_ok, on_err)
}

/// WebIDL `PromiseCall` reaction: always wraps `val` via a fresh `PromiseResolver::resolve`
/// so returned `Promise`/thenable values run `PromiseResolveThenableJob` while plain
/// values settle synchronously on the first microtask turn.
pub(crate) fn p_resolve_then2<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Option<Local<'s, v8::Value>>,
    on_ok: Local<'s, v8::Function>,
    on_err: Local<'s, v8::Function>,
) -> Option<Local<'s, v8::Promise>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let v = val.unwrap_or_else(|| v8::undefined(scope).into());
    let _ = resolver.resolve(scope, v);
    resolver.get_promise(scope).then2(scope, on_ok, on_err)
}

/// Attach a single fulfillment handler via native `v8::Promise::then` (monkeypatch-safe).
pub(crate) fn p_then1<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Option<Local<'s, v8::Value>>,
    on_ok: Local<'s, v8::Function>,
) -> Option<Local<'s, v8::Promise>> {
    let pr = p_to_promise(scope, val)?;
    pr.then(scope, on_ok)
}

pub(crate) fn settle_box_ok(
    scope: &mut v8::PinScope<'_, '_>,
    pbox: Local<'_, v8::Array>,
    val: Option<Local<'_, v8::Value>>,
) {
    if let Some(res) = idx_fn(scope, pbox, 1) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let arg = val.unwrap_or(undef);
        let _ = res.call(scope, undef, &[arg]);
    }
}

pub(crate) fn settle_box_err(
    scope: &mut v8::PinScope<'_, '_>,
    pbox: Local<'_, v8::Array>,
    err: Local<'_, v8::Value>,
    mark_handled: bool,
) {
    if let Some(rej) = idx_fn(scope, pbox, 2) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = rej.call(scope, undef, &[err]);
    }
    if mark_handled {
        if let Some(pr) = pbox
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
        {
            pr.mark_as_handled();
        }
    }
}

fn tee_ensure_reader_mode<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ts: Local<'_, v8::Array>,
    want_byob: bool,
) -> Option<Local<'s, v8::Object>> {
    let cur_byob = idx_bool(scope, ts, 20);
    if cur_byob == want_byob {
        return idx_obj(scope, ts, 0);
    }
    let slot = idx_i32(scope, ts, 13).unwrap_or(-1);
    let orig_stream = idx_obj(scope, ts, 19)?;
    let orig_rec = idx_arr(scope, ts, 15)?;
    if let Some(old_reader) = idx_obj(scope, ts, 0) {
        super::streams_reader::rs_reader_release_lock(scope, global, slot, old_reader, orig_rec);
    }
    let new_reader = super::streams_core::rs_create_reader(
        scope,
        global,
        slot,
        orig_stream,
        orig_rec,
        want_byob,
    )?;
    ts.set_index(scope, 0, new_reader.into());
    ts.set_index(scope, 20, v8::Boolean::new(scope, want_byob).into());
    super::streams_core::attach_tee_closed_watcher(scope, orig_rec, ts);
    Some(new_reader)
}

fn tee_pull_step<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ts: Local<'_, v8::Array>,
    for_branch2: bool,
) -> Option<Local<'s, v8::Value>> {
    if idx_bool(scope, ts, 3) {
        let tv = v8::Boolean::new(scope, true);
        ts.set_index(scope, 4, tv.into());
        if for_branch2 {
            ts.set_index(scope, 21, tv.into());
        }
        return p_to_promise(scope, None).map(Into::into);
    }
    let tv = v8::Boolean::new(scope, true);
    let fv = v8::Boolean::new(scope, false);
    ts.set_index(scope, 3, tv.into());
    ts.set_index(scope, 4, fv.into());
    ts.set_index(scope, 21, fv.into());

    let is_byte = idx_bool(scope, ts, 16);
    let mut is_byob_pull = false;
    let rp: Local<v8::Value> = if is_byte {
        let ctrl_idx = if for_branch2 { 2 } else { 1 };
        let byob_view = idx_obj(scope, ts, ctrl_idx)
            .and_then(|c| get_prop(scope, c, "byobRequest"))
            .and_then(as_obj)
            .and_then(|br| get_prop(scope, br, "view"))
            .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
            .filter(|v| {
                v.byte_length() > 0 && v.buffer(scope).is_some_and(|ab| !ab.was_detached())
            });
        if let Some(view) = byob_view {
            is_byob_pull = true;
            let byob_reader = tee_ensure_reader_mode(scope, global, ts, true)?;
            crate::webidl::fetch::blob_form::call_method(
                scope,
                byob_reader,
                "read",
                &[view.into()],
            )?
        } else {
            let _ = tee_ensure_reader_mode(scope, global, ts, false)?;
            let rec = idx_arr(scope, ts, 15)?;
            super::streams_reader::rs_read_internal_null_proto(scope, global, rec)?.into()
        }
    } else if let Some(rec) = idx_arr(scope, ts, 15) {
        // Use internal null-prototype read so patched Object.prototype.then / Promise.prototype.then
        // are never invoked during tee() (WHATWG Streams non-observability).
        super::streams_reader::rs_read_internal_null_proto(scope, global, rec)?.into()
    } else {
        let reader = idx_obj(scope, ts, 0)?;
        crate::webidl::fetch::blob_form::call_method(scope, reader, "read", &[])?
    };

    let c_ok = v8::Array::new(scope, 4);
    let k16 = v8::Integer::new(scope, 16);
    c_ok.set_index(scope, 0, k16.into());
    c_ok.set_index(scope, 1, ts.into());
    c_ok.set_index(scope, 2, v8::Boolean::new(scope, is_byob_pull).into());
    c_ok.set_index(scope, 3, v8::Boolean::new(scope, for_branch2).into());
    let f_ok = crate::webidl::dom::dom_wrap_sel::mk_fn(
        scope,
        super::streams_core::cb_stream_runtime_cb,
        "",
        1,
        c_ok.into(),
    );

    let c_er = v8::Array::new(scope, 3);
    let k17 = v8::Integer::new(scope, 17);
    c_er.set_index(scope, 0, k17.into());
    c_er.set_index(scope, 1, ts.into());
    c_er.set_index(scope, 2, fv.into());
    let f_er = crate::webidl::dom::dom_wrap_sel::mk_fn(
        scope,
        super::streams_core::cb_stream_runtime_cb,
        "",
        1,
        c_er.into(),
    );

    p_then2(scope, Some(rp), f_ok, f_er).map(Into::into)
}

fn clone_uint8_chunk<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Ok(u8a) = Local::<v8::ArrayBufferView>::try_from(val) else {
        return val;
    };
    let len = u8a.byte_length();
    let mut buf = vec![0u8; len];
    u8a.copy_contents(&mut buf);
    let store = v8::ArrayBuffer::new_backing_store_from_vec(buf).make_shared();
    let ab = v8::ArrayBuffer::with_backing_store(scope, &store);
    v8::Uint8Array::new(scope, ab, 0, len)
        .map(Into::into)
        .unwrap_or(val)
}

fn tee_error_branches(
    scope: &mut v8::PinScope<'_, '_>,
    ts: Local<'_, v8::Array>,
    err: Local<'_, v8::Value>,
) {
    use crate::webidl::fetch::blob_form::call_method;
    let canceled1 = idx_bool(scope, ts, 5);
    let canceled2 = idx_bool(scope, ts, 6);
    if !canceled1 {
        if let Some(c) = idx_obj(scope, ts, 1) {
            let _ = call_method(scope, c, "error", &[err]);
        }
    }
    if !canceled2 {
        if let Some(c) = idx_obj(scope, ts, 2) {
            let _ = call_method(scope, c, "error", &[err]);
        }
    }
    if (!canceled1 || !canceled2) && !idx_bool(scope, ts, 12) {
        let tv = v8::Boolean::new(scope, true);
        ts.set_index(scope, 12, tv.into());
        if let Some(cbox) = idx_arr(scope, ts, 9) {
            super::streams_ts::settle_any_box_ok(scope, cbox, None);
        }
    }
}

pub(crate) fn handle_tee_runtime_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    kind: i32,
    args: &FunctionCallbackArguments,
) -> Option<Local<'s, v8::Value>> {
    use crate::webidl::fetch::blob_form::call_method;
    let ts = idx_arr(scope, ctx, 1)?;
    match kind {
        15 => {
            let for_b2 = idx_u32(scope, ctx, 2).is_some_and(|i| i == 1);
            tee_pull_step(scope, global, ts, for_b2)
        }
        16 => {
            let fv = v8::Boolean::new(scope, false);
            let was_read_again = idx_bool(scope, ts, 4);
            let was_read_again_b2 = idx_bool(scope, ts, 21);
            let is_byob_pull = idx_bool(scope, ctx, 2);
            let for_b2 = idx_bool(scope, ctx, 3);
            ts.set_index(scope, 3, fv.into());
            ts.set_index(scope, 4, fv.into());
            ts.set_index(scope, 21, fv.into());
            let canceled1 = idx_bool(scope, ts, 5);
            let canceled2 = idx_bool(scope, ts, 6);
            let res_o = as_obj(args.get(0));
            let done = res_o
                .and_then(|o| get_prop(scope, o, "done"))
                .is_some_and(|v| v.boolean_value(scope));
            let c1 = idx_obj(scope, ts, 1);
            let c2 = idx_obj(scope, ts, 2);
            if done {
                let val = res_o
                    .and_then(|o| get_prop(scope, o, "value"))
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let (for_c, for_ctrl, oth_c, oth_ctrl) = if for_b2 {
                    (canceled2, c2, canceled1, c1)
                } else {
                    (canceled1, c1, canceled2, c2)
                };
                for (canceled, ctrl_opt) in [(canceled1, c1), (canceled2, c2)] {
                    if !canceled {
                        if let Some(c) = ctrl_opt {
                            v8::tc_scope!(let tc, scope);
                            let _ = call_method(tc, c, "close", &[]);
                            if tc.has_caught() {
                                tc.reset();
                            }
                        }
                    }
                }
                if is_byob_pull {
                    if !for_c {
                        if let Some(c) = for_ctrl {
                            v8::tc_scope!(let tc, scope);
                            if let Some(br) = prop_obj(tc, c, "byobRequest") {
                                if val.is_array_buffer_view() {
                                    let _ = call_method(tc, br, "respondWithNewView", &[val]);
                                } else {
                                    let z = v8::Integer::new(tc, 0);
                                    let _ = call_method(tc, br, "respond", &[z.into()]);
                                }
                                if tc.has_caught() {
                                    tc.reset();
                                }
                            }
                        }
                    }
                    if !oth_c {
                        if let Some(c) = oth_ctrl {
                            v8::tc_scope!(let tc, scope);
                            if let Some(br) = prop_obj(tc, c, "byobRequest") {
                                let z = v8::Integer::new(tc, 0);
                                let _ = call_method(tc, br, "respond", &[z.into()]);
                                if tc.has_caught() {
                                    tc.reset();
                                }
                            }
                        }
                    }
                } else {
                    for (canceled, ctrl_opt) in [(canceled1, c1), (canceled2, c2)] {
                        if !canceled {
                            if let Some(c) = ctrl_opt {
                                v8::tc_scope!(let tc, scope);
                                if let Some(br) = prop_obj(tc, c, "byobRequest") {
                                    let z = v8::Integer::new(tc, 0);
                                    let _ = call_method(tc, br, "respond", &[z.into()]);
                                    if tc.has_caught() {
                                        tc.reset();
                                    }
                                }
                            }
                        }
                    }
                }
                if !idx_bool(scope, ts, 12) {
                    let tv = v8::Boolean::new(scope, true);
                    ts.set_index(scope, 12, tv.into());
                    if let Some(cbox) = idx_arr(scope, ts, 9) {
                        super::streams_ts::settle_any_box_ok(scope, cbox, None);
                    }
                }
            } else {
                let val = res_o
                    .and_then(|o| get_prop(scope, o, "value"))
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let is_byte = idx_bool(scope, ts, 16);
                if is_byob_pull {
                    let (for_c, for_ctrl, oth_c, oth_ctrl) = if for_b2 {
                        (canceled2, c2, canceled1, c1)
                    } else {
                        (canceled1, c1, canceled2, c2)
                    };
                    let cloned_other = if !for_c && !oth_c {
                        clone_uint8_chunk(scope, val)
                    } else {
                        val
                    };
                    if !for_c {
                        if let Some(c) = for_ctrl {
                            v8::tc_scope!(let tc, scope);
                            if let Some(br) = prop_obj(tc, c, "byobRequest") {
                                let _ = call_method(tc, br, "respondWithNewView", &[val]);
                            } else {
                                let _ = call_method(tc, c, "enqueue", &[val]);
                            }
                            if tc.has_caught() {
                                tc.reset();
                            }
                        }
                    }
                    if !oth_c {
                        if let Some(c) = oth_ctrl {
                            v8::tc_scope!(let tc, scope);
                            let _ = call_method(tc, c, "enqueue", &[cloned_other]);
                            if tc.has_caught() {
                                tc.reset();
                            }
                        }
                    }
                } else {
                    let val2 = if !canceled1 && !canceled2 && (val.is_uint8_array() || is_byte) {
                        clone_uint8_chunk(scope, val)
                    } else {
                        val
                    };
                    if !canceled1 {
                        if let Some(c) = c1 {
                            v8::tc_scope!(let tc, scope);
                            let _ = call_method(tc, c, "enqueue", &[val]);
                            if tc.has_caught() {
                                tc.reset();
                            }
                        }
                    }
                    if !canceled2 {
                        if let Some(c) = c2 {
                            v8::tc_scope!(let tc, scope);
                            let _ = call_method(tc, c, "enqueue", &[val2]);
                            if tc.has_caught() {
                                tc.reset();
                            }
                        }
                    }
                }
                if idx_bool(scope, ts, 18) {
                    ts.set_index(scope, 18, fv.into());
                    let derr = ts
                        .get_index(scope, 17)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    tee_error_branches(scope, ts, derr);
                    return None;
                }
                if was_read_again && (!canceled1 || !canceled2) {
                    let slot = idx_i32(scope, ts, 13).unwrap_or(-1);
                    let demand_for = |sc: &mut v8::PinScope<'_, '_>, bi: u32| -> bool {
                        let c_flag = if bi == 10 { canceled1 } else { canceled2 };
                        !c_flag
                            && idx_obj(sc, ts, bi)
                                .and_then(|rs| super::streams_core::rs_rec(sc, global, slot, rs))
                                .is_some_and(|r| {
                                    let p_def = idx_arr(sc, r, 6).is_some_and(|p| p.length() > 0);
                                    let p_byob = idx_arr(sc, r, 21).is_some_and(|p| p.length() > 0);
                                    p_def || p_byob
                                })
                    };
                    let d1 = demand_for(scope, 10);
                    let d2 = demand_for(scope, 11);
                    if was_read_again_b2 && d2 {
                        let _ = tee_pull_step(scope, global, ts, true);
                    } else if d1 {
                        let _ = tee_pull_step(scope, global, ts, false);
                    } else if d2 {
                        let _ = tee_pull_step(scope, global, ts, true);
                    }
                }
            }
            None
        }
        17 => {
            let from_closed = idx_bool(scope, ctx, 2);
            if from_closed {
                let want_gen = idx_i32(scope, ctx, 3).unwrap_or(0);
                let cur_gen = idx_i32(scope, ts, 22).unwrap_or(0);
                if want_gen != cur_gen {
                    return None;
                }
            }
            let reading = idx_bool(scope, ts, 3);
            let err = args.get(0);
            if from_closed && reading {
                ts.set_index(scope, 17, err);
                ts.set_index(scope, 18, v8::Boolean::new(scope, true).into());
                return None;
            }
            let fv = v8::Boolean::new(scope, false);
            ts.set_index(scope, 3, fv.into());
            ts.set_index(scope, 4, fv.into());
            ts.set_index(scope, 18, fv.into());
            tee_error_branches(scope, ts, err);
            None
        }
        19 => {
            let bidx = idx_u32(scope, ctx, 2).unwrap_or(0);
            let tv = v8::Boolean::new(scope, true);
            ts.set_index(scope, 5 + bidx, tv.into());
            ts.set_index(scope, 7 + bidx, args.get(0));
            let c1 = idx_bool(scope, ts, 5);
            let c2 = idx_bool(scope, ts, 6);
            let settled = idx_bool(scope, ts, 12);
            if c1 && c2 && !settled {
                ts.set_index(scope, 12, tv.into());
                let reasons = v8::Array::new(scope, 2);
                let r1 = ts
                    .get_index(scope, 7)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let r2 = ts
                    .get_index(scope, 8)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                reasons.set_index(scope, 0, r1);
                reasons.set_index(scope, 1, r2);
                if let Some(cbox) = idx_arr(scope, ts, 9) {
                    let cp_opt = if let Some(rec) = idx_arr(scope, ts, 15) {
                        super::streams_core::rs_cancel_impl(scope, global, rec, reasons.into())
                    } else if let Some(reader) = idx_obj(scope, ts, 0) {
                        call_method(scope, reader, "cancel", &[reasons.into()])
                    } else {
                        None
                    };
                    if let Some(cp) = cp_opt {
                        let ok_c = v8::Array::new(scope, 3);
                        ok_c.set_index(scope, 0, v8::Integer::new(scope, 24).into());
                        ok_c.set_index(scope, 1, cbox.into());
                        ok_c.set_index(scope, 2, v8::Boolean::new(scope, false).into());
                        let er_c = v8::Array::new(scope, 3);
                        er_c.set_index(scope, 0, v8::Integer::new(scope, 24).into());
                        er_c.set_index(scope, 1, cbox.into());
                        er_c.set_index(scope, 2, v8::Boolean::new(scope, true).into());
                        let ok_f = crate::webidl::dom::dom_wrap_sel::mk_fn(
                            scope,
                            super::streams_core::cb_stream_runtime_cb,
                            "",
                            0,
                            ok_c.into(),
                        );
                        let er_f = crate::webidl::dom::dom_wrap_sel::mk_fn(
                            scope,
                            super::streams_core::cb_stream_runtime_cb,
                            "",
                            1,
                            er_c.into(),
                        );
                        if let Some(p) = p_then2(scope, Some(cp), ok_f, er_f) {
                            p.mark_as_handled();
                        }
                    }
                }
            }
            idx_arr(scope, ts, 9).and_then(|b| b.get_index(scope, 0))
        }
        _ => None,
    }
}

fn ws_writer_rec_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:w_rec");
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn ws_init_writer(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    w: Local<'_, v8::Object>,
) {
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 1, tv.into());
    rec.set_index(scope, 14, w.into());
    let st = super::streams_ts::ws_state(scope, rec);
    let close_req = idx_bool(scope, rec, 15);
    let bp = idx_bool(scope, rec, 10);
    if let Some(rbox) = super::streams_ts::mk_resolver_box(scope) {
        match st {
            super::streams_ts::WS_WRITABLE => {
                if close_req || !bp {
                    super::streams_ts::settle_any_box_ok(scope, rbox, None);
                }
            }
            super::streams_ts::WS_CLOSED => {
                super::streams_ts::settle_any_box_ok(scope, rbox, None);
            }
            _ => {
                let err = rec
                    .get_index(scope, 4)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                super::streams_ts::settle_any_box_err(scope, rbox, err, true);
            }
        }
        rec.set_index(scope, 9, rbox.into());
    }
    if let Some(cbox) = super::streams_ts::mk_resolver_box(scope) {
        match st {
            super::streams_ts::WS_ERRORED => {
                let err = rec
                    .get_index(scope, 4)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                super::streams_ts::settle_any_box_err(scope, cbox, err, true);
            }
            super::streams_ts::WS_CLOSED => {
                super::streams_ts::settle_any_box_ok(scope, cbox, None);
            }
            _ => {}
        }
        rec.set_index(scope, 13, cbox.into());
    }
    let pk = ws_writer_rec_key(scope);
    let _ = w.set_private(scope, pk, rec.into());
}

webidl_cb!(fn cb_ws_writer_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'WritableStreamDefaultWriter': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'WritableStreamDefaultWriter': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(rec) = priv_get_val(scope, args.get(0), super::streams_core::PRIV_WS_REC)
        .and_then(as_arr)
    else {
        throw_type_error(
            scope,
            "Failed to construct 'WritableStreamDefaultWriter': parameter 1 is not of type 'WritableStream'.",
        );
        return;
    };
    if idx_bool(scope, rec, 1) {
        throw_type_error(
            scope,
            "Failed to construct 'WritableStreamDefaultWriter': Cannot create writer when WritableStream is locked",
        );
        return;
    }
    ws_init_writer(scope, global, rec, args.this());
    rv.set(args.this().into());
});

webidl_cb!(fn cb_ws_writer_member(scope, args, mut rv) {
    let mk = args.data().int32_value(scope).unwrap_or(0);
    let pk = ws_writer_rec_key(scope);
    let Some(rec) = args.this().get_private(scope, pk).and_then(as_arr) else {
        if matches!(mk, 0 | 1 | 2 | 4 | 5) {
            let msg = v8_str(scope, "Illegal invocation");
            let err = v8::Exception::type_error(scope, msg);
            rv_opt(&mut rv, p_reject_native(scope, err));
        } else {
            throw_type_error(scope, "Illegal invocation");
        }
        return;
    };
    let global = scope.get_current_context().global(scope);
    let ctx = v8::Array::new(scope, 4);
    let k13 = v8::Integer::new(scope, 13);
    let kv = v8::Integer::new(scope, mk);
    ctx.set_index(scope, 0, k13.into());
    ctx.set_index(scope, 1, rec.into());
    ctx.set_index(scope, 2, kv.into());
    ctx.set_index(scope, 3, args.this().into());
    rv_opt(&mut rv, super::streams_wt::handle_ws_runtime_cb(scope, global, ctx, &args));
});

pub(crate) fn install_ws_writer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_global: Local<'_, v8::Object>,
    target_global: Local<'_, v8::Object>,
    slot_v: Local<'s, v8::Value>,
) {
    let wk = v8_str(scope, "WritableStreamDefaultWriter");
    if target_global
        .has_own_property(scope, wk.into())
        .unwrap_or(false)
    {
        return;
    }
    let ctor = mk_ctor(
        scope,
        cb_ws_writer_ctor,
        "WritableStreamDefaultWriter",
        1,
        slot_v,
    );
    let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
    for (name, len, mk) in [
        ("write", 1, 0),
        ("close", 0, 1),
        ("abort", 0, 2),
        ("releaseLock", 0, 3),
    ] {
        let kv: Local<v8::Value> = v8::Integer::new(scope, mk).into();
        let f = crate::webidl::dom::dom_wrap_sel::mk_fn(scope, cb_ws_writer_member, name, len, kv);
        crate::webidl::fetch::blob_form::set_prop(scope, proto, name, f.into());
    }
    for (name, mk) in [("ready", 4), ("closed", 5), ("desiredSize", 6)] {
        let kv: Local<v8::Value> = v8::Integer::new(scope, mk).into();
        def_acc_data(scope, proto, name, cb_ws_writer_member, None, Some(kv));
    }
    seal_ctor_proto(scope, target_global, ctor.into());
    crate::webidl::fetch::blob_form::set_prop(
        scope,
        target_global,
        "WritableStreamDefaultWriter",
        ctor.into(),
    );
    let _ = call_global(scope, host_global, "_markNativeProto", &[proto.into()]);
}

pub(crate) fn view_element_size_and_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    view_val: Local<'s, v8::Value>,
) -> (usize, Option<Local<'s, v8::Function>>) {
    if view_val.is_data_view() {
        let ctor = prop_fn(scope, global, "DataView");
        return (1, ctor);
    }
    let elem_sz = as_obj(view_val)
        .and_then(|o| get_prop(scope, o, "BYTES_PER_ELEMENT"))
        .and_then(|v| v.uint32_value(scope))
        .map(|n| n as usize)
        .filter(|&n| n > 0)
        .unwrap_or(1);
    let ctor_name = if view_val.is_uint8_array() {
        "Uint8Array"
    } else if view_val.is_int8_array() {
        "Int8Array"
    } else if view_val.is_uint8_clamped_array() {
        "Uint8ClampedArray"
    } else if view_val.is_int16_array() {
        "Int16Array"
    } else if view_val.is_uint16_array() {
        "Uint16Array"
    } else if view_val.is_int32_array() {
        "Int32Array"
    } else if view_val.is_uint32_array() {
        "Uint32Array"
    } else if view_val.is_float32_array() {
        "Float32Array"
    } else if view_val.is_float64_array() {
        "Float64Array"
    } else if view_val.is_big_int64_array() {
        "BigInt64Array"
    } else if view_val.is_big_uint64_array() {
        "BigUint64Array"
    } else if view_val.is_float16_array() {
        "Float16Array"
    } else {
        "Uint8Array"
    };
    let ctor = prop_fn(scope, global, ctor_name);
    (elem_sz, ctor)
}

pub(crate) fn construct_view<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctor_opt: Option<Local<'_, v8::Function>>,
    ab: Local<'_, v8::ArrayBuffer>,
    byte_offset: usize,
    byte_length: usize,
    elem_size: usize,
) -> Option<Local<'s, v8::Value>> {
    if let Some(ctor) = ctor_opt {
        let is_dv =
            get_prop(scope, global, "DataView").is_some_and(|dv| dv.strict_equals(ctor.into()));
        let off_v = v8::Number::new(scope, byte_offset as f64);
        let len_arg = if is_dv {
            byte_length
        } else {
            byte_length / elem_size.max(1)
        };
        let len_v = v8::Number::new(scope, len_arg as f64);
        if let Some(inst) = ctor.new_instance(scope, &[ab.into(), off_v.into(), len_v.into()]) {
            return Some(inst.into());
        }
    }
    v8::Uint8Array::new(scope, ab, byte_offset, byte_length).map(Into::into)
}

pub(crate) fn transfer_array_buffer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ab: Local<'s, v8::ArrayBuffer>,
) -> Result<Local<'s, v8::ArrayBuffer>, Local<'s, v8::Value>> {
    if ab.was_detached() {
        let msg = v8_str(scope, "Cannot perform transfer on a detached ArrayBuffer");
        return Err(v8::Exception::type_error(scope, msg));
    }
    v8::tc_scope!(let tc, scope);
    let transferred = crate::webidl::fetch::blob_form::call_method(tc, ab.into(), "transfer", &[])
        .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok());
    if tc.has_caught() {
        let ex = tc.exception().unwrap_or_else(|| {
            let m = v8_str(tc, "ArrayBuffer is not detachable");
            v8::Exception::type_error(tc, m)
        });
        tc.reset();
        return Err(ex);
    }
    transferred.ok_or_else(|| {
        let msg = v8_str(tc, "ArrayBuffer is not detachable");
        v8::Exception::type_error(tc, msg)
    })
}
