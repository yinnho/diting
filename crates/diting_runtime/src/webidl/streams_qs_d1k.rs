//! Phase D1k (split): Native `CountQueuingStrategy`, `ByteLengthQueuingStrategy`,
//! and shared WHATWG Streams QueuingStrategy validation helpers.

use v8::{
    self, FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue,
};

use super::blob_form_d1e::{call_global, get_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor};
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_dom_canvas::alloc_patch_slot;
use super::v8_util::read_slot_arr;

pub(crate) fn streams_qs_external_refs() -> [RawCb; 7] {
    [
        cb_qs_ctor,
        cb_qs_hwm,
        cb_qs_size_get,
        cb_cqs_size,
        cb_blqs_size,
        cb_ws_writer_ctor,
        cb_ws_writer_member,
    ]
}

fn qs_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>, kind: i32) -> Local<'s, v8::Private> {
    let name = if kind == 0 {
        "diting:cqs_hwm"
    } else {
        "diting:blqs_hwm"
    };
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
}

unsafe extern "C" fn cb_cqs_size(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::Number::new(scope, 1.0).into());
}

unsafe extern "C" fn cb_blqs_size(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let chunk = args.get(0);
    if chunk.is_null_or_undefined() {
        throw_type_error(
            scope,
            "Cannot read properties of undefined (reading 'byteLength')",
        );
        return;
    }
    let Some(obj) = chunk.to_object(scope) else {
        return;
    };
    let bk = v8_str(scope, "byteLength");
    if let Some(v) = obj.get(scope, bk.into()) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_qs_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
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
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            &format!("Failed to construct '{name}': 1 argument required, but only 0 present."),
        );
        return;
    }
    let init = args.get(0);
    if init.is_null_or_undefined() || (!init.is_object() && !init.is_function()) {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct '{name}': The provided value is not of type 'QueuingStrategyInit'."
            ),
        );
        return;
    }
    let Ok(init_obj) = Local::<v8::Object>::try_from(init) else {
        return;
    };
    let hk = v8_str(scope, "highWaterMark");
    let Some(hv) = init_obj.get(scope, hk.into()) else {
        return;
    };
    if hv.is_undefined() {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct '{name}': Failed to read the 'highWaterMark' property from 'QueuingStrategyInit': Required member is undefined."
            ),
        );
        return;
    }
    let Some(num) = hv.to_number(scope) else {
        return;
    };
    let pk = qs_priv_key(scope, kind);
    let _ = args.this().set_private(scope, pk, num.into());
    rv.set(args.this().into());
}

unsafe extern "C" fn cb_qs_hwm(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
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
}

unsafe extern "C" fn cb_qs_size_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let data = args.data();
    if let Ok(arr) = Local::<v8::Array>::try_from(data) {
        let kind = arr
            .get_index(scope, 0)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let pk = qs_priv_key(scope, kind);
        if args
            .this()
            .get_private(scope, pk)
            .is_none_or(|v| v.is_undefined())
        {
            throw_type_error(scope, "Illegal invocation");
            return;
        }
        if let Some(f) = arr.get_index(scope, 1) {
            rv.set(f);
        }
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
    if let Some(f) =
        read_slot_arr(scope, global, qs_slot).and_then(|arr| arr.get_index(scope, kind as u32))
    {
        rv.set(f);
    }
}

pub(crate) fn install_queuing_strategies_on(
    scope: &mut v8::PinScope<'_, '_>,
    host_global: Local<'_, v8::Object>,
    target_global: Local<'_, v8::Object>,
) {
    let Some(cqs_size) = make_native_fn(scope, cb_cqs_size, "size", 0, None) else {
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
        let proto = get_prop(scope, ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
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
        seal_ctor_proto(scope, host_global, ctor.into());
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
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let desc = v8::Object::new(scope);
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    super::blob_form_d1e::set_prop(scope, desc, "value", proto);
    super::blob_form_d1e::set_prop(scope, desc, "writable", fv);
    super::blob_form_d1e::set_prop(scope, desc, "enumerable", fv);
    super::blob_form_d1e::set_prop(scope, desc, "configurable", fv);
    let pk = v8_str(scope, "prototype");
    v8::tc_scope!(let tc, scope);
    let _ = super::blob_form_d1e::call_method(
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
    let strat_obj = Local::<v8::Object>::try_from(raw_strat).ok()?;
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
    } else if let Ok(f) = Local::<v8::Function>::try_from(sv) {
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

/// Create a deferred promise box `[promise, resolve, reject]`.
#[allow(dead_code)]
pub(crate) fn mk_promise_box<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let pbox = v8::Array::new(scope, 3);
    let ec = v8::Array::new(scope, 2);
    let k18 = v8::Integer::new(scope, 18);
    ec.set_index(scope, 0, k18.into());
    ec.set_index(scope, 1, pbox.into());
    let exec = super::dom_wrap_sel_d1h::mk_fn(
        scope,
        super::streams_d1k::cb_stream_runtime_cb,
        "",
        2,
        ec.into(),
    );
    let p = pctor.new_instance(scope, &[exec.into()])?;
    pbox.set_index(scope, 0, p.into());
    Some(pbox)
}

pub(crate) fn settle_box_ok(
    scope: &mut v8::PinScope<'_, '_>,
    pbox: Local<'_, v8::Array>,
    val: Option<Local<'_, v8::Value>>,
) {
    if let Some(res) = pbox
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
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
    if let Some(rej) = pbox
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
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
    let cur_byob = ts
        .get_index(scope, 20)
        .is_some_and(|v| v.boolean_value(scope));
    if cur_byob == want_byob {
        return ts
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    let slot = ts
        .get_index(scope, 13)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let orig_stream = ts
        .get_index(scope, 19)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let orig_rec = ts
        .get_index(scope, 15)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    if let Some(old_reader) = ts
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        super::streams_reader_d1k::rs_reader_release_lock(
            scope, global, slot, old_reader, orig_rec,
        );
    }
    let new_reader = super::streams_d1k::rs_create_reader(
        scope,
        global,
        slot,
        orig_stream,
        orig_rec,
        want_byob,
    )?;
    ts.set_index(scope, 0, new_reader.into());
    ts.set_index(scope, 20, v8::Boolean::new(scope, want_byob).into());
    super::streams_d1k::attach_tee_closed_watcher(scope, orig_rec, ts);
    Some(new_reader)
}

fn tee_pull_step<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ts: Local<'_, v8::Array>,
    for_branch2: bool,
) -> Option<Local<'s, v8::Value>> {
    if ts
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope))
    {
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

    let is_byte = ts
        .get_index(scope, 16)
        .is_some_and(|v| v.boolean_value(scope));
    let mut is_byob_pull = false;
    let rp: Local<v8::Value> = if is_byte {
        let ctrl_idx = if for_branch2 { 2 } else { 1 };
        let byob_len = ts
            .get_index(scope, ctrl_idx)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "byobRequest"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|br| get_prop(scope, br, "view"))
            .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
            .map(|v| v.byte_length())
            .filter(|&n| n > 0);
        if let Some(vlen) = byob_len {
            is_byob_pull = true;
            let byob_reader = tee_ensure_reader_mode(scope, global, ts, true)?;
            let ab = v8::ArrayBuffer::new(scope, vlen);
            let fresh_view = v8::Uint8Array::new(scope, ab, 0, vlen)?;
            super::blob_form_d1e::call_method(scope, byob_reader, "read", &[fresh_view.into()])?
        } else {
            let _ = tee_ensure_reader_mode(scope, global, ts, false)?;
            let rec = ts
                .get_index(scope, 15)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
            super::streams_reader_d1k::rs_read_internal_null_proto(scope, global, rec)?.into()
        }
    } else if let Some(rec) = ts
        .get_index(scope, 15)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        // Use internal null-prototype read so patched Object.prototype.then / Promise.prototype.then
        // are never invoked during tee() (WHATWG Streams non-observability).
        super::streams_reader_d1k::rs_read_internal_null_proto(scope, global, rec)?.into()
    } else {
        let reader = ts
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
        super::blob_form_d1e::call_method(scope, reader, "read", &[])?
    };

    let c_ok = v8::Array::new(scope, 4);
    let k16 = v8::Integer::new(scope, 16);
    c_ok.set_index(scope, 0, k16.into());
    c_ok.set_index(scope, 1, ts.into());
    c_ok.set_index(scope, 2, v8::Boolean::new(scope, is_byob_pull).into());
    c_ok.set_index(scope, 3, v8::Boolean::new(scope, for_branch2).into());
    let f_ok = super::dom_wrap_sel_d1h::mk_fn(
        scope,
        super::streams_d1k::cb_stream_runtime_cb,
        "",
        1,
        c_ok.into(),
    );

    let c_er = v8::Array::new(scope, 3);
    let k17 = v8::Integer::new(scope, 17);
    c_er.set_index(scope, 0, k17.into());
    c_er.set_index(scope, 1, ts.into());
    c_er.set_index(scope, 2, fv.into());
    let f_er = super::dom_wrap_sel_d1h::mk_fn(
        scope,
        super::streams_d1k::cb_stream_runtime_cb,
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

fn deliver_byob_or_enqueue(
    scope: &mut v8::PinScope<'_, '_>,
    ctrl: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    use super::blob_form_d1e::call_method;
    if let (Some(br), Ok(src_view)) = (
        get_prop(scope, ctrl, "byobRequest").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        Local::<v8::ArrayBufferView>::try_from(val),
    ) {
        if let Some(dst_view) =
            get_prop(scope, br, "view").and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
        {
            let n = src_view.byte_length();
            if n > 0 && dst_view.byte_length() >= n {
                if let Some(dst_ab) = dst_view.buffer(scope) {
                    let mut tmp = vec![0u8; n];
                    src_view.copy_contents(&mut tmp);
                    let off = dst_view.byte_offset();
                    let bs = dst_ab.get_backing_store();
                    for (i, &b) in tmp.iter().enumerate() {
                        if off + i < bs.len() {
                            bs[off + i].set(b);
                        }
                    }
                    let nv = v8::Integer::new_from_unsigned(scope, n as u32);
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(tc, br, "respond", &[nv.into()]);
                    if tc.has_caught() {
                        tc.reset();
                    }
                    return;
                }
            }
        }
    }
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, ctrl, "enqueue", &[val]);
    if tc.has_caught() {
        tc.reset();
    }
}

fn tee_error_branches(
    scope: &mut v8::PinScope<'_, '_>,
    ts: Local<'_, v8::Array>,
    err: Local<'_, v8::Value>,
) {
    use super::blob_form_d1e::call_method;
    let canceled1 = ts
        .get_index(scope, 5)
        .is_some_and(|v| v.boolean_value(scope));
    let canceled2 = ts
        .get_index(scope, 6)
        .is_some_and(|v| v.boolean_value(scope));
    if !canceled1 {
        if let Some(c) = ts
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, c, "error", &[err]);
        }
    }
    if !canceled2 {
        if let Some(c) = ts
            .get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, c, "error", &[err]);
        }
    }
    if (!canceled1 || !canceled2)
        && !ts
            .get_index(scope, 12)
            .is_some_and(|v| v.boolean_value(scope))
    {
        let tv = v8::Boolean::new(scope, true);
        ts.set_index(scope, 12, tv.into());
        if let Some(cbox) = ts
            .get_index(scope, 9)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            super::streams_ts_d1k::settle_any_box_ok(scope, cbox, None);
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
    use super::blob_form_d1e::call_method;
    let ts = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    match kind {
        15 => {
            let for_b2 = ctx
                .get_index(scope, 2)
                .and_then(|v| v.uint32_value(scope))
                .is_some_and(|i| i == 1);
            tee_pull_step(scope, global, ts, for_b2)
        }
        16 => {
            let fv = v8::Boolean::new(scope, false);
            let was_read_again = ts
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope));
            let was_read_again_b2 = ts
                .get_index(scope, 21)
                .is_some_and(|v| v.boolean_value(scope));
            let is_byob_pull = ctx
                .get_index(scope, 2)
                .is_some_and(|v| v.boolean_value(scope));
            let for_b2 = ctx
                .get_index(scope, 3)
                .is_some_and(|v| v.boolean_value(scope));
            ts.set_index(scope, 3, fv.into());
            ts.set_index(scope, 4, fv.into());
            ts.set_index(scope, 21, fv.into());
            let canceled1 = ts
                .get_index(scope, 5)
                .is_some_and(|v| v.boolean_value(scope));
            let canceled2 = ts
                .get_index(scope, 6)
                .is_some_and(|v| v.boolean_value(scope));
            let res_o = Local::<v8::Object>::try_from(args.get(0)).ok();
            let done = res_o
                .and_then(|o| get_prop(scope, o, "done"))
                .is_some_and(|v| v.boolean_value(scope));
            let c1 = ts
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let c2 = ts
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if done {
                for (canceled, ctrl_opt) in [(canceled1, c1), (canceled2, c2)] {
                    if !canceled {
                        if let Some(c) = ctrl_opt {
                            v8::tc_scope!(let tc, scope);
                            let _ = call_method(tc, c, "close", &[]);
                            if tc.has_caught() {
                                tc.reset();
                            }
                            if let Some(br) = get_prop(tc, c, "byobRequest")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                let z = v8::Integer::new(tc, 0);
                                let _ = call_method(tc, br, "respond", &[z.into()]);
                                if tc.has_caught() {
                                    tc.reset();
                                }
                            }
                        }
                    }
                }
                if !ts
                    .get_index(scope, 12)
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    let tv = v8::Boolean::new(scope, true);
                    ts.set_index(scope, 12, tv.into());
                    if let Some(cbox) = ts
                        .get_index(scope, 9)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        super::streams_ts_d1k::settle_any_box_ok(scope, cbox, None);
                    }
                }
            } else {
                let val = res_o
                    .and_then(|o| get_prop(scope, o, "value"))
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let is_byte = ts
                    .get_index(scope, 16)
                    .is_some_and(|v| v.boolean_value(scope));
                if is_byob_pull {
                    let (for_c, for_ctrl, oth_c, oth_ctrl) = if for_b2 {
                        (canceled2, c2, canceled1, c1)
                    } else {
                        (canceled1, c1, canceled2, c2)
                    };
                    let cloned_other = if !oth_c {
                        clone_uint8_chunk(scope, val)
                    } else {
                        val
                    };
                    if !for_c {
                        if let Some(c) = for_ctrl {
                            deliver_byob_or_enqueue(scope, c, val);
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
                if ts
                    .get_index(scope, 18)
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    ts.set_index(scope, 18, fv.into());
                    let derr = ts
                        .get_index(scope, 17)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    tee_error_branches(scope, ts, derr);
                    return None;
                }
                if was_read_again && (!canceled1 || !canceled2) {
                    let slot = ts
                        .get_index(scope, 13)
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(-1);
                    let demand_for = |sc: &mut v8::PinScope<'_, '_>, bi: u32| -> bool {
                        let c_flag = if bi == 10 { canceled1 } else { canceled2 };
                        !c_flag
                            && ts
                                .get_index(sc, bi)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                .and_then(|rs| super::streams_d1k::rs_rec(sc, global, slot, rs))
                                .is_some_and(|r| {
                                    let p_def = r
                                        .get_index(sc, 6)
                                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                                        .is_some_and(|p| p.length() > 0);
                                    let p_byob = r
                                        .get_index(sc, 21)
                                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                                        .is_some_and(|p| p.length() > 0);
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
            let from_closed = ctx
                .get_index(scope, 2)
                .is_some_and(|v| v.boolean_value(scope));
            if from_closed {
                let want_gen = ctx
                    .get_index(scope, 3)
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                let cur_gen = ts
                    .get_index(scope, 22)
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if want_gen != cur_gen {
                    return None;
                }
            }
            let reading = ts
                .get_index(scope, 3)
                .is_some_and(|v| v.boolean_value(scope));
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
            let bidx = ctx
                .get_index(scope, 2)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let tv = v8::Boolean::new(scope, true);
            ts.set_index(scope, 5 + bidx, tv.into());
            ts.set_index(scope, 7 + bidx, args.get(0));
            let c1 = ts
                .get_index(scope, 5)
                .is_some_and(|v| v.boolean_value(scope));
            let c2 = ts
                .get_index(scope, 6)
                .is_some_and(|v| v.boolean_value(scope));
            let settled = ts
                .get_index(scope, 12)
                .is_some_and(|v| v.boolean_value(scope));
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
                if let Some(cbox) = ts
                    .get_index(scope, 9)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    let cp_opt = if let Some(rec) = ts
                        .get_index(scope, 15)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        super::streams_d1k::rs_cancel_impl(scope, global, rec, reasons.into())
                    } else if let Some(reader) = ts
                        .get_index(scope, 0)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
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
                        let ok_f = super::dom_wrap_sel_d1h::mk_fn(
                            scope,
                            super::streams_d1k::cb_stream_runtime_cb,
                            "",
                            0,
                            ok_c.into(),
                        );
                        let er_f = super::dom_wrap_sel_d1h::mk_fn(
                            scope,
                            super::streams_d1k::cb_stream_runtime_cb,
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
            ts.get_index(scope, 9)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|b| b.get_index(scope, 0))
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
    let st = super::streams_ts_d1k::ws_state(scope, rec);
    let close_req = rec
        .get_index(scope, 15)
        .is_some_and(|v| v.boolean_value(scope));
    let bp = rec
        .get_index(scope, 10)
        .is_some_and(|v| v.boolean_value(scope));
    if let Some(rbox) = super::streams_ts_d1k::mk_resolver_box(scope) {
        match st {
            super::streams_ts_d1k::WS_WRITABLE => {
                if close_req || !bp {
                    super::streams_ts_d1k::settle_any_box_ok(scope, rbox, None);
                }
            }
            super::streams_ts_d1k::WS_CLOSED => {
                super::streams_ts_d1k::settle_any_box_ok(scope, rbox, None);
            }
            _ => {
                let err = rec
                    .get_index(scope, 4)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                super::streams_ts_d1k::settle_any_box_err(scope, rbox, err, true);
            }
        }
        rec.set_index(scope, 9, rbox.into());
    }
    if let Some(cbox) = super::streams_ts_d1k::mk_resolver_box(scope) {
        match st {
            super::streams_ts_d1k::WS_ERRORED => {
                let err = rec
                    .get_index(scope, 4)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                super::streams_ts_d1k::settle_any_box_err(scope, cbox, err, true);
            }
            super::streams_ts_d1k::WS_CLOSED => {
                super::streams_ts_d1k::settle_any_box_ok(scope, cbox, None);
            }
            _ => {}
        }
        rec.set_index(scope, 13, cbox.into());
    }
    let pk = ws_writer_rec_key(scope);
    let _ = w.set_private(scope, pk, rec.into());
}

unsafe extern "C" fn cb_ws_writer_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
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
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(rec) = super::streams_d1k::st_wm(scope, global, slot, 2)
        .and_then(|wm| super::finalize_window::wm_get(scope, wm, args.get(0)))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        throw_type_error(
            scope,
            "Failed to construct 'WritableStreamDefaultWriter': parameter 1 is not of type 'WritableStream'.",
        );
        return;
    };
    if rec
        .get_index(scope, 1)
        .is_some_and(|v| v.boolean_value(scope))
    {
        throw_type_error(
            scope,
            "Failed to construct 'WritableStreamDefaultWriter': Cannot create writer when WritableStream is locked",
        );
        return;
    }
    ws_init_writer(scope, global, rec, args.this());
    rv.set(args.this().into());
}

unsafe extern "C" fn cb_ws_writer_member(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let mk = args.data().int32_value(scope).unwrap_or(0);
    let pk = ws_writer_rec_key(scope);
    let Some(rec) = args
        .this()
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        if matches!(mk, 0 | 1 | 2 | 4 | 5) {
            let msg = v8_str(scope, "Illegal invocation");
            let err = v8::Exception::type_error(scope, msg);
            if let Some(p) = p_reject_native(scope, err) {
                rv.set(p.into());
            }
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
    if let Some(res) = super::streams_wt_d1k::handle_ws_runtime_cb(scope, global, ctx, &args) {
        rv.set(res);
    }
}

pub(crate) fn install_ws_writer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot_v: Local<'s, v8::Value>,
) {
    if get_prop(scope, global, "WritableStreamDefaultWriter").is_some_and(|v| !v.is_undefined()) {
        return;
    }
    let ctor = mk_ctor(
        scope,
        cb_ws_writer_ctor,
        "WritableStreamDefaultWriter",
        1,
        slot_v,
    );
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    for (name, len, mk) in [
        ("write", 1, 0),
        ("close", 0, 1),
        ("abort", 0, 2),
        ("releaseLock", 0, 3),
    ] {
        let kv: Local<v8::Value> = v8::Integer::new(scope, mk).into();
        let f = super::dom_wrap_sel_d1h::mk_fn(scope, cb_ws_writer_member, name, len, kv);
        super::blob_form_d1e::set_prop(scope, proto, name, f.into());
    }
    for (name, mk) in [("ready", 4), ("closed", 5), ("desiredSize", 6)] {
        let kv: Local<v8::Value> = v8::Integer::new(scope, mk).into();
        def_acc_data(scope, proto, name, cb_ws_writer_member, None, Some(kv));
    }
    seal_ctor_proto(scope, global, ctor.into());
    super::blob_form_d1e::set_prop(scope, global, "WritableStreamDefaultWriter", ctor.into());
    let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
}

pub(crate) fn view_element_size_and_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    view_val: Local<'s, v8::Value>,
) -> (usize, Option<Local<'s, v8::Function>>) {
    if view_val.is_data_view() {
        let ctor = get_prop(scope, global, "DataView")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok());
        return (1, ctor);
    }
    let elem_sz = Local::<v8::Object>::try_from(view_val)
        .ok()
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
    let ctor =
        get_prop(scope, global, ctor_name).and_then(|v| Local::<v8::Function>::try_from(v).ok());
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
    let transferred = super::blob_form_d1e::call_method(tc, ab.into(), "transfer", &[])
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
