//! Phase D1k (split): Native `WritableStream`, `WritableStreamDefaultController`,
//! and `TransformStream`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop};
use super::convert::throw_type_error;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::event_hooks_d1j::is_instance_of_ctor;
use super::finalize_window::{make_native_fn, wm_get, wm_set};
use super::streams_d1k::{
    cb_stream_runtime_cb, ctrl_close_impl, ctrl_enqueue_impl, ctrl_error_impl, illegal_ctor_throw,
    init_reader_closed_resolver, mk_iter_res, p_reject, p_resolve, rs_cancel_impl, rs_from_aux,
    rs_pull_if_needed, rs_rec, st_wm,
};

pub(crate) unsafe extern "C" fn cb_ws_ctrl_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    illegal_ctor_throw(scope, &args);
}

pub(crate) unsafe extern "C" fn cb_ws_ctrl_error(_: *const FunctionCallbackInfo) {}

pub(crate) unsafe extern "C" fn cb_ws_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let sink =
        Local::<v8::Object>::try_from(args.get(0)).unwrap_or_else(|_| v8::Object::new(scope));
    let ctrl = v8::Object::new(scope);
    if let Some(p) = get_prop(scope, global, "WritableStreamDefaultController")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        ctrl.set_prototype(scope, p);
    }
    let rec = v8::Array::new(scope, 3);
    let fv = v8::Boolean::new(scope, false);
    rec.set_index(scope, 0, sink.into());
    rec.set_index(scope, 1, fv.into());
    rec.set_index(scope, 2, ctrl.into());
    if let Some(wm) = st_wm(scope, global, slot, 2) {
        wm_set(scope, wm, args.this().into(), rec.into());
    }
    rv.set(args.this().into());
}

pub(crate) unsafe extern "C" fn cb_ws_locked(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let locked = st_wm(scope, global, slot, 2)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|r| r.get_index(scope, 1))
        .is_some_and(|v| v.boolean_value(scope));
    rv.set(v8::Boolean::new(scope, locked).into());
}

pub(crate) unsafe extern "C" fn cb_ws_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    let global = scope.get_current_context().global(scope);
    match kind {
        // 0: getWriter()
        0 => {
            let Some(rec) = st_wm(scope, global, slot, 2)
                .and_then(|wm| wm_get(scope, wm, args.this().into()))
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            if rec
                .get_index(scope, 1)
                .is_some_and(|v| v.boolean_value(scope))
            {
                throw_type_error(
                    scope,
                    "Failed to execute 'getWriter' on 'WritableStream': Cannot create writer when WritableStream is locked",
                );
                return;
            }
            let tv = v8::Boolean::new(scope, true);
            rec.set_index(scope, 1, tv.into());
            let w = v8::Object::new(scope);
            for (name, len, mk) in [
                ("write", 1, 0),
                ("close", 0, 1),
                ("abort", 0, 2),
                ("releaseLock", 0, 3),
            ] {
                let c = v8::Array::new(scope, 3);
                let k13 = v8::Integer::new(scope, 13);
                let kv = v8::Integer::new(scope, mk);
                c.set_index(scope, 0, k13.into());
                c.set_index(scope, 1, rec.into());
                c.set_index(scope, 2, kv.into());
                let f = mk_fn(scope, cb_stream_runtime_cb, name, len, c.into());
                set_prop(scope, w, name, f.into());
            }
            for (name, mk) in [("ready", 4), ("closed", 5), ("desiredSize", 6)] {
                let c = v8::Array::new(scope, 3);
                let k13 = v8::Integer::new(scope, 13);
                let kv = v8::Integer::new(scope, mk);
                c.set_index(scope, 0, k13.into());
                c.set_index(scope, 1, rec.into());
                c.set_index(scope, 2, kv.into());
                def_acc_data(scope, w, name, cb_stream_runtime_cb, None, Some(c.into()));
            }
            rv.set(w.into());
        }
        // 1: close() / 2: abort()
        1 | 2 => {
            if let Some(p) = p_resolve(scope, global, None) {
                rv.set(p);
            }
        }
        _ => {}
    }
}

pub(crate) unsafe extern "C" fn cb_ts_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let transformer =
        Local::<v8::Object>::try_from(args.get(0)).unwrap_or_else(|_| v8::Object::new(scope));
    let rc_box = v8::Array::new(scope, 1);
    let nv = v8::null(scope);
    rc_box.set_index(scope, 0, nv.into());

    fn mk_cb<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        rc_box: Local<'_, v8::Array>,
        transformer: Local<'_, v8::Object>,
        sub: i32,
        name: &str,
        len: i32,
        ctrl: Option<Local<'_, v8::Object>>,
    ) -> Local<'s, v8::Function> {
        let c = v8::Array::new(sc, 5);
        let k14 = v8::Integer::new(sc, 14);
        let sv = v8::Integer::new(sc, sub);
        c.set_index(sc, 0, k14.into());
        c.set_index(sc, 1, sv.into());
        c.set_index(sc, 2, rc_box.into());
        c.set_index(sc, 3, transformer.into());
        if let Some(co) = ctrl {
            c.set_index(sc, 4, co.into());
        }
        mk_fn(sc, cb_stream_runtime_cb, name, len, c.into())
    }

    let ctrl = v8::Object::new(scope);
    let c_enq = mk_cb(scope, rc_box, transformer, 1, "enqueue", 1, None);
    let c_cls = mk_cb(scope, rc_box, transformer, 2, "close", 0, None);
    let c_err = mk_cb(scope, rc_box, transformer, 3, "error", 1, None);
    set_prop(scope, ctrl, "enqueue", c_enq.into());
    set_prop(scope, ctrl, "close", c_cls.into());
    set_prop(scope, ctrl, "error", c_err.into());

    let rs_src = v8::Object::new(scope);
    let s_fn = mk_cb(scope, rc_box, transformer, 0, "start", 1, None);
    set_prop(scope, rs_src, "start", s_fn.into());

    let ws_sink = v8::Object::new(scope);
    let w_fn = mk_cb(scope, rc_box, transformer, 4, "write", 1, Some(ctrl));
    let cl_fn = mk_cb(scope, rc_box, transformer, 5, "close", 0, Some(ctrl));
    set_prop(scope, ws_sink, "write", w_fn.into());
    set_prop(scope, ws_sink, "close", cl_fn.into());

    let (Some(rs_ctor), Some(ws_ctor)) = (
        get_prop(scope, global, "ReadableStream")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        get_prop(scope, global, "WritableStream")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) else {
        return;
    };
    let readable = rs_ctor.new_instance(scope, &[rs_src.into()]);
    let writable = ws_ctor.new_instance(scope, &[ws_sink.into()]);
    let this = args.this();
    if let Some(ls) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(r) = readable {
            set_prop(scope, ls, "readable", r.into());
        }
        if let Some(w) = writable {
            set_prop(scope, ls, "writable", w.into());
        }
    }
    rv.set(this.into());
}

pub(crate) fn install_writable_transform<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    slot_v: Local<'s, v8::Value>,
    undef: Local<'s, v8::Value>,
) {
    // WritableStreamDefaultController
    {
        let ctor = mk_ctor(
            scope,
            cb_ws_ctrl_ctor,
            "WritableStreamDefaultController",
            0,
            undef,
        );
        let proto = get_prop(scope, ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        let f_err = make_native_fn(scope, cb_ws_ctrl_error, "error", 0, None).unwrap();
        set_prop(scope, proto, "error", f_err.into());
        set_prop(
            scope,
            global,
            "WritableStreamDefaultController",
            ctor.into(),
        );
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // WritableStream
    if get_prop(scope, global, "WritableStream").is_none_or(|v| v.is_undefined()) {
        let ctor = mk_ctor(scope, cb_ws_ctor, "WritableStream", 0, slot_v);
        let proto = get_prop(scope, ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        def_acc_data(scope, proto, "locked", cb_ws_locked, None, Some(slot_v));
        for (name, k) in [("getWriter", 0), ("close", 1), ("abort", 2)] {
            let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | k).into();
            let f = mk_fn(scope, cb_ws_method, name, 0, d);
            set_prop(scope, proto, name, f.into());
        }
        set_prop(scope, global, "WritableStream", ctor.into());
    }

    // TransformStream
    if get_prop(scope, global, "TransformStream").is_none_or(|v| v.is_undefined()) {
        let ctor = mk_ctor(scope, cb_ts_ctor, "TransformStream", 0, undef);
        set_prop(scope, global, "TransformStream", ctor.into());
    }
}

pub(crate) unsafe extern "C" fn cb_rs_ctrl_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    illegal_ctor_throw(scope, &args);
}

pub(crate) unsafe extern "C" fn cb_rs_ctrl_desired(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::Integer::new(scope, 1).into());
}

pub(crate) unsafe extern "C" fn cb_rs_ctrl_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    let global = scope.get_current_context().global(scope);
    let Some((_, rec)) = rs_from_aux(scope, global, slot, args.this()) else {
        return;
    };
    match kind {
        0 => ctrl_close_impl(scope, rec),
        1 => ctrl_enqueue_impl(scope, rec, args.get(0)),
        2 => ctrl_error_impl(scope, rec, args.get(0)),
        _ => {}
    }
}

pub(crate) unsafe extern "C" fn cb_rs_reader_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStreamDefaultReader': 1 argument required, but only 0 present.",
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let stream_val = args.get(0);
    let is_rs = get_prop(scope, global, "ReadableStream")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, stream_val, c));
    if !is_rs {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStreamDefaultReader': parameter 1 is not of type 'ReadableStream'.",
        );
        return;
    }
    let Ok(stream) = Local::<v8::Object>::try_from(stream_val) else {
        return;
    };
    let Some(rec) = rs_rec(scope, global, slot, stream) else {
        return;
    };
    if rec
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope))
    {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStreamDefaultReader': ReadableStreamDefaultReader constructor can only accept readable streams that are not yet locked to a reader",
        );
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 4, tv.into());
    init_reader_closed_resolver(scope, global, rec);
    if let Some(wm_aux) = st_wm(scope, global, slot, 1) {
        wm_set(scope, wm_aux, args.this().into(), stream.into());
    }
    rv.set(args.this().into());
}

pub(crate) unsafe extern "C" fn cb_rs_reader_closed(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some((_, rec)) = rs_from_aux(scope, global, slot, args.this()) else {
        return;
    };
    if let Some(p) = rec
        .get_index(scope, 8)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|b| b.get_index(scope, 0))
    {
        rv.set(p);
        return;
    }
    init_reader_closed_resolver(scope, global, rec);
    if let Some(p) = rec
        .get_index(scope, 8)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|b| b.get_index(scope, 0))
    {
        rv.set(p);
    }
}

pub(crate) unsafe extern "C" fn cb_rs_reader_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    let global = scope.get_current_context().global(scope);
    let Some((_, rec)) = rs_from_aux(scope, global, slot, args.this()) else {
        if matches!(kind, 0 | 2) {
            let msg = super::blob_form_d1e::v8_str(
                scope,
                "ReadableStreamDefaultReader is not locked to a stream",
            );
            let err = v8::Exception::type_error(scope, msg);
            if let Some(p) = p_reject(scope, global, err) {
                rv.set(p);
            }
        }
        return;
    };
    match kind {
        0 => {
            if let Some(q) = rec
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if q.length() > 0 {
                    let v = call_method(scope, q.into(), "shift", &[])
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let obj = mk_iter_res(scope, v, false);
                    if let Some(p) = p_resolve(scope, global, Some(obj.into())) {
                        rv.set(p);
                    }
                    rs_pull_if_needed(scope, global, rec);
                    return;
                }
            }
            if rec
                .get_index(scope, 2)
                .is_some_and(|v| v.boolean_value(scope))
            {
                if let Some(err) = rec
                    .get_index(scope, 3)
                    .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                {
                    if let Some(p) = p_reject(scope, global, err) {
                        rv.set(p);
                    }
                    return;
                }
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let obj = mk_iter_res(scope, undef, true);
                if let Some(p) = p_resolve(scope, global, Some(obj.into())) {
                    rv.set(p);
                }
                return;
            }
            if let Some(pctor) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let c4 = v8::Array::new(scope, 2);
                let k4 = v8::Integer::new(scope, 4);
                c4.set_index(scope, 0, k4.into());
                c4.set_index(scope, 1, rec.into());
                let exec = mk_fn(scope, cb_stream_runtime_cb, "", 2, c4.into());
                if let Some(p) = pctor.new_instance(scope, &[exec.into()]) {
                    rv.set(p.into());
                }
            }
            rs_pull_if_needed(scope, global, rec);
        }
        1 => {
            if let Some(pending) = rec
                .get_index(scope, 6)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if pending.length() > 0 {
                    let fresh = v8::Array::new(scope, 0);
                    rec.set_index(scope, 6, fresh.into());
                    let msg = super::blob_form_d1e::v8_str(
                        scope,
                        "Reader was released before read settled",
                    );
                    let err = v8::Exception::type_error(scope, msg);
                    let undef: Local<v8::Value> = v8::undefined(scope).into();
                    for i in 0..pending.length() {
                        if let Some(rej) = pending
                            .get_index(scope, i)
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                            .and_then(|w| w.get_index(scope, 1))
                            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                        {
                            let _ = rej.call(scope, undef, &[err]);
                        }
                    }
                }
            }
            let fv = v8::Boolean::new(scope, false);
            rec.set_index(scope, 4, fv.into());
            if let Some(wm_aux) = st_wm(scope, global, slot, 1) {
                let _ = call_method(scope, wm_aux, "delete", &[args.this().into()]);
            }
        }
        2 => {
            if let Some(p) = rs_cancel_impl(scope, global, rec, args.get(0)) {
                rv.set(p);
            }
        }
        _ => {}
    }
}

fn tee_pull_step<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ts: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    if ts
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope))
    {
        let tv = v8::Boolean::new(scope, true);
        ts.set_index(scope, 4, tv.into());
        return p_resolve(scope, global, None);
    }
    let reader = ts
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let tv = v8::Boolean::new(scope, true);
    let fv = v8::Boolean::new(scope, false);
    ts.set_index(scope, 3, tv.into());
    ts.set_index(scope, 4, fv.into());
    let rp = call_method(scope, reader, "read", &[])
        .and_then(|v| p_resolve(scope, global, Some(v)))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let c_ok = v8::Array::new(scope, 2);
    let k16 = v8::Integer::new(scope, 16);
    c_ok.set_index(scope, 0, k16.into());
    c_ok.set_index(scope, 1, ts.into());
    let f_ok = mk_fn(scope, cb_stream_runtime_cb, "", 1, c_ok.into());

    let c_er = v8::Array::new(scope, 2);
    let k17 = v8::Integer::new(scope, 17);
    c_er.set_index(scope, 0, k17.into());
    c_er.set_index(scope, 1, ts.into());
    let f_er = mk_fn(scope, cb_stream_runtime_cb, "", 1, c_er.into());

    call_method(scope, rp, "then", &[f_ok.into(), f_er.into()])
}

fn clone_uint8_chunk<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Ok(u8a) = Local::<v8::Uint8Array>::try_from(val) else {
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

pub(crate) fn handle_tee_runtime_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    kind: i32,
    args: &FunctionCallbackArguments,
) -> Option<Local<'s, v8::Value>> {
    let ts = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    match kind {
        15 => tee_pull_step(scope, global, ts),
        16 => {
            let fv = v8::Boolean::new(scope, false);
            let was_read_again = ts
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope));
            ts.set_index(scope, 3, fv.into());
            ts.set_index(scope, 4, fv.into());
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
                if !canceled1 {
                    if let Some(c) = c1 {
                        let _ = call_method(scope, c, "close", &[]);
                    }
                }
                if !canceled2 {
                    if let Some(c) = c2 {
                        let _ = call_method(scope, c, "close", &[]);
                    }
                }
                if !ts
                    .get_index(scope, 12)
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    let tv = v8::Boolean::new(scope, true);
                    ts.set_index(scope, 12, tv.into());
                    if let Some(res_fn) = ts
                        .get_index(scope, 9)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        .and_then(|b| b.get_index(scope, 1))
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let undef: Local<v8::Value> = v8::undefined(scope).into();
                        let _ = res_fn.call(scope, undef, &[undef]);
                    }
                }
            } else {
                let val = res_o
                    .and_then(|o| get_prop(scope, o, "value"))
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let val2 = if !canceled1 && !canceled2 && val.is_uint8_array() {
                    clone_uint8_chunk(scope, val)
                } else {
                    val
                };
                if !canceled1 {
                    if let Some(c) = c1 {
                        let _ = call_method(scope, c, "enqueue", &[val]);
                    }
                }
                if !canceled2 {
                    if let Some(c) = c2 {
                        let _ = call_method(scope, c, "enqueue", &[val2]);
                    }
                }
                if was_read_again && (!canceled1 || !canceled2) {
                    let slot = ts
                        .get_index(scope, 13)
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(-1);
                    let still_demanded = [10u32, 11u32].into_iter().any(|bi| {
                        let c_flag = if bi == 10 { canceled1 } else { canceled2 };
                        !c_flag
                            && ts
                                .get_index(scope, bi)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                .and_then(|rs| rs_rec(scope, global, slot, rs))
                                .and_then(|r| r.get_index(scope, 6))
                                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                                .is_some_and(|p| p.length() > 0)
                    });
                    if still_demanded {
                        let _ = tee_pull_step(scope, global, ts);
                    }
                }
            }
            None
        }
        17 => {
            let fv = v8::Boolean::new(scope, false);
            ts.set_index(scope, 3, fv.into());
            ts.set_index(scope, 4, fv.into());
            let err = args.get(0);
            for i in [1u32, 2u32] {
                if let Some(c) = ts
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let _ = call_method(scope, c, "error", &[err]);
                }
            }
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
                if let (Some(reader), Some(cbox)) = (
                    ts.get_index(scope, 0)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    ts.get_index(scope, 9)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
                ) {
                    if let (Some(cp), Some(res_f), Some(rej_f)) = (
                        call_method(scope, reader, "cancel", &[reasons.into()])
                            .and_then(|v| p_resolve(scope, global, Some(v)))
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                        cbox.get_index(scope, 1),
                        cbox.get_index(scope, 2),
                    ) {
                        let _ = call_method(scope, cp, "then", &[res_f, rej_f]);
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
