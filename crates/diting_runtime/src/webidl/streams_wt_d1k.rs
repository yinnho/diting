//! Phase D1k (split): Native `WritableStream`, `WritableStreamDefaultController`,
//! and `TransformStream`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, get_prop, set_prop};
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{make_native_fn, wm_get, wm_set};
use super::streams_d1k::{cb_stream_runtime_cb, illegal_ctor_throw, p_resolve, st_wm};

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
