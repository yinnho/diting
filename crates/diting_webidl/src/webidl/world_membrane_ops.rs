//! Pure native Rust V8 wrapper callbacks for the per-world WebIDL membrane
//! (`Navigation`, `Element`, `File`/`Blob`, `FormData`, and cross-world `Event`
//! views).

use super::super::v8_util::set_prop_bool;
use super::*;

type MsWObjOp<'s> = (
    Local<'s, v8::Array>,
    Local<'s, v8::Array>,
    Local<'s, v8::Object>,
    i32,
);

fn unpack_ms_w_obj_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'_, v8::Value>,
) -> Option<MsWObjOp<'s>> {
    let ctx = as_arr(data)?;
    let ms = idx_arr(scope, ctx, 0)?;
    let w = idx_arr(scope, ctx, 1)?;
    let obj = idx_obj(scope, ctx, 2)?;
    let op = idx_i32(scope, ctx, 3).unwrap_or(-1);
    Some((ms, w, obj, op))
}

// ============================================================================
// File / Blob wrapper
// ============================================================================

webidl_cb!(pub(super) fn cb_file_op(scope, global, args, mut rv) {
    let Some((ms, w, real_file, op)) = unpack_ms_w_obj_op(scope, args.data()) else {
        return;
    };
    match op {
        0 => {
            if !call_slot_rv(scope, ms, MS_ORIG_FILE_NAME_GET, real_file, &[], &mut rv) {
                rv.set(v8_str(scope, "").into());
            }
        }
        1 => {
            if !call_slot_rv(scope, ms, MS_ORIG_FILE_LM_GET, real_file, &[], &mut rv) {
                rv.set_int32(0);
            }
        }
        2 => {
            call_slot_rv(scope, ms, MS_ORIG_FILE_WRP_GET, real_file, &[], &mut rv);
        }
        3 => {
            if !call_slot_rv(scope, ms, MS_ORIG_BLOB_SIZE_GET, real_file, &[], &mut rv) {
                rv.set_int32(0);
            }
        }
        4 => {
            if !call_slot_rv(scope, ms, MS_ORIG_BLOB_TYPE_GET, real_file, &[], &mut rv) {
                rv.set(v8_str(scope, "").into());
            }
        }
        5 | 6 => {
            let slot = if op == 5 {
                MS_ORIG_BLOB_TEXT
            } else {
                MS_ORIG_BLOB_AB
            };
            call_slot_rv(scope, ms, slot, real_file, &[], &mut rv);
        }
        7 => {
            let call_args = collect_args(&args);
            if let Some(f) = idx_fn(scope, ms, MS_ORIG_BLOB_SLICE) {
                if let Some(r) = f.call(scope, real_file.into(), &call_args) {
                    rv.set(wrap_file(scope, global, ms, w, r));
                }
            }
        }
        _ => {}
    }
});

fn wrap_file<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    real_val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let real_file = match prep_wrap(scope, ms, w, real_val) {
        Ok(o) => o,
        Err(v) => return v,
    };
    let is_file = proto_chain_matches(scope, global, real_file, "File");
    let obj = obj_with_global_proto(scope, global, if is_file { "File" } else { "Blob" });
    let base = [ms.into(), w.into(), real_file.into()];
    if is_file {
        def_op_getters(
            scope,
            obj,
            cb_file_op,
            &base,
            &[("name", 0), ("lastModified", 1)],
        );
        if idx_fn(scope, ms, MS_ORIG_FILE_WRP_GET).is_some() {
            def_op_getters(scope, obj, cb_file_op, &base, &[("webkitRelativePath", 2)]);
        }
    }
    def_op_getters(scope, obj, cb_file_op, &base, &[("size", 3), ("type", 4)]);
    def_op_methods(
        scope,
        obj,
        cb_file_op,
        &base,
        &[
            ("text", "text", 0, 5),
            ("arrayBuffer", "arrayBuffer", 0, 6),
            ("slice", "slice", 0, 7),
        ],
    );
    record_wrapper(scope, ms, w, real_file, obj.into());
    obj.into()
}

fn wrap_fd_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if is_non_fn_obj(val) {
        if let Some(obj) = as_obj(val) {
            if proto_chain_matches(scope, global, obj, "Blob")
                || proto_chain_matches(scope, global, obj, "File")
            {
                return wrap_file(scope, global, ms, w, val);
            }
        }
    }
    val
}

// ============================================================================
// FormData wrapper (+ iterators & forEach)
// ============================================================================

webidl_cb!(pub(super) fn cb_fd_iter_next(scope, global, args, mut rv) {
    let Some((ms, w)) = unpack_ms_w(scope, args.data()) else {
        return;
    };
    let Some(ictx) = as_arr(args.data()) else {
        return;
    };
    let Some(inner_it) = idx_obj(scope, ictx, 2) else {
        return;
    };
    let is_entries = idx_bool(scope, ictx, 3);
    let Some(step) = call_method(scope, inner_it, "next", &[]).and_then(as_obj) else {
        return;
    };
    let res = v8::Object::new(scope);
    if prop_bool(scope, step, "done") {
        let undef = v8::undefined(scope);
        set_prop(scope, res, "value", undef.into());
        set_prop_bool(scope, res, "done", true);
        rv.set(res.into());
        return;
    }
    let raw_val = get_prop(scope, step, "value").unwrap_or_else(|| v8::undefined(scope).into());
    let out_val: Local<v8::Value> = if is_entries {
        if let Some(pair) = as_obj(raw_val) {
            let k = pair
                .get_index(scope, 0)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let v = pair
                .get_index(scope, 1)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let wv = wrap_fd_val(scope, global, ms, w, v);
            v8::Array::new_with_elements(scope, &[k, wv]).into()
        } else {
            raw_val
        }
    } else {
        wrap_fd_val(scope, global, ms, w, raw_val)
    };
    set_prop(scope, res, "value", out_val);
    set_prop_bool(scope, res, "done", false);
    rv.set(res.into());
});

fn make_wrapped_fd_iter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    inner_it: Local<'s, v8::Object>,
    is_entries: bool,
) -> Local<'s, v8::Object> {
    let iter = v8::Object::new(scope);
    if let Some(ip) = ms.get_index(scope, MS_ITER_PROTO).filter(|v| v.is_object()) {
        let _ = iter.set_prototype(scope, ip);
    }
    let ent_b = v8::Boolean::new(scope, is_entries);
    let ictx =
        v8::Array::new_with_elements(scope, &[ms.into(), w.into(), inner_it.into(), ent_b.into()]);
    if let Some(next_fn) = make_native_fn(scope, cb_fd_iter_next, "next", 0, Some(ictx.into())) {
        def_method(scope, iter, "next", next_fn.into());
    }
    iter
}

webidl_cb!(pub(super) fn cb_fd_foreach_cb(scope, global, args) {
    let Some((ms, w)) = unpack_ms_w(scope, args.data()) else {
        return;
    };
    let Some(fctx) = as_arr(args.data()) else {
        return;
    };
    let Some(wrapper_obj) = fctx.get_index(scope, 2) else {
        return;
    };
    let Some(user_cb) = idx_fn(scope, fctx, 3) else {
        throw_type_error(scope, "cb.call is not a function");
        return;
    };
    let this_arg = fctx
        .get_index(scope, 4)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let wv = wrap_fd_val(scope, global, ms, w, args.get(0));
    let _ = user_cb.call(scope, this_arg, &[wv, args.get(1), wrapper_obj]);
});

webidl_cb!(pub(super) fn cb_fd_op(scope, global, args, mut rv) {
    let Some((ms, w)) = unpack_ms_w(scope, args.data()) else {
        return;
    };
    let Some(ctx) = as_arr(args.data()) else {
        return;
    };
    let Some(real_fd) = idx_obj(scope, ctx, 2) else {
        return;
    };
    let Some(wrapper_obj) = ctx.get_index(scope, 3) else {
        return;
    };
    let op = idx_i32(scope, ctx, 4).unwrap_or(-1);
    match op {
        0 => {
            if let Some(f) = idx_fn(scope, ms, MS_ORIG_FD_GET) {
                if let Some(r) = f.call(scope, real_fd.into(), &[args.get(0)]) {
                    rv.set(wrap_fd_val(scope, global, ms, w, r));
                }
            }
        }
        1 => {
            if let Some(f) = idx_fn(scope, ms, MS_ORIG_FD_GET_ALL) {
                if let Some(r) = f.call(scope, real_fd.into(), &[args.get(0)]) {
                    if let Some(arr) = as_arr(r) {
                        let len = arr.length();
                        let out = v8::Array::new(scope, len as i32);
                        for i in 0..len {
                            if let Some(el) = arr.get_index(scope, i) {
                                let wv = wrap_fd_val(scope, global, ms, w, el);
                                out.set_index(scope, i, wv);
                            }
                        }
                        rv.set(out.into());
                    } else {
                        rv.set(r);
                    }
                }
            }
        }
        2 | 3 => {
            let slot = if op == 2 {
                MS_ORIG_FD_SET
            } else {
                MS_ORIG_FD_APPEND
            };
            let mut call_args = Vec::with_capacity(3);
            call_args.push(args.get(0));
            call_args.push(unwrap_val(scope, ms, args.get(1)));
            if args.length() >= 3 {
                call_args.push(args.get(2));
            }
            call_slot_rv(scope, ms, slot, real_fd, &call_args, &mut rv);
        }
        4 | 5 => {
            let slot = if op == 4 {
                MS_ORIG_FD_DELETE
            } else {
                MS_ORIG_FD_HAS
            };
            call_slot_rv(scope, ms, slot, real_fd, &[args.get(0)], &mut rv);
        }
        6 => {
            call_slot_rv(scope, ms, MS_ORIG_FD_KEYS, real_fd, &[], &mut rv);
        }
        7 | 8 => {
            let is_entries = op == 8;
            let slot = if is_entries {
                MS_ORIG_FD_ENTRIES
            } else {
                MS_ORIG_FD_VALUES
            };
            if let Some(it_obj) = idx_fn(scope, ms, slot)
                .and_then(|f| f.call(scope, real_fd.into(), &[]))
                .and_then(as_obj)
            {
                rv.set(make_wrapped_fd_iter(scope, ms, w, it_obj, is_entries).into());
            }
        }
        9 => {
            let fctx = v8::Array::new_with_elements(
                scope,
                &[ms.into(), w.into(), wrapper_obj, args.get(0), args.get(1)],
            );
            let orig_fe = idx_fn(scope, ms, MS_ORIG_FD_FOR_EACH);
            let tramp = make_native_fn(scope, cb_fd_foreach_cb, "", 2, Some(fctx.into()));
            if let (Some(f), Some(tramp)) = (orig_fe, tramp) {
                let _ = f.call(scope, real_fd.into(), &[tramp.into()]);
            }
        }
        _ => {}
    }
});

fn wrap_form_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    real_val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let real_fd = match prep_wrap(scope, ms, w, real_val) {
        Ok(o) => o,
        Err(v) => return v,
    };
    let obj = obj_with_global_proto(scope, global, "FormData");
    let base = [ms.into(), w.into(), real_fd.into(), obj.into()];
    let mut entries_fn_opt = None;
    for (prop, fn_name, len, op) in [
        ("get", "get", 1, 0),
        ("getAll", "getAll", 1, 1),
        ("set", "set", 2, 2),
        ("append", "append", 2, 3),
        ("delete", "del", 1, 4),
        ("has", "has", 1, 5),
        ("keys", "keys", 0, 6),
        ("values", "values", 0, 7),
        ("entries", "entries", 0, 8),
        ("forEach", "forEach", 2, 9),
    ] {
        let d = mk_op_arr(scope, &base, op);
        if let Some(mf) = make_native_fn(scope, cb_fd_op, fn_name, len, Some(d)) {
            def_method(scope, obj, prop, mf.into());
            if op == 8 {
                entries_fn_opt = Some(mf);
            }
        }
    }
    if let Some(ef) = entries_fn_opt {
        let iter_sym = v8::Symbol::get_iterator(scope);
        def_sym_method(scope, obj, iter_sym, ef.into());
    }
    record_wrapper(scope, ms, w, real_fd, obj.into());
    obj.into()
}

// ============================================================================
// Element Proxy wrapper
// ============================================================================

pub(super) fn maybe_wrap_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if is_non_fn_obj(val) {
        if let Some(obj) = as_obj(val) {
            if proto_chain_matches(scope, global, obj, "Element") {
                return wrap_element(scope, ms, w, val);
            }
        }
    }
    val
}

webidl_cb!(pub(super) fn cb_el_listener_wrap(scope, args, mut rv) {
    let Some(lctx) = as_arr(args.data()) else {
        return;
    };
    let Some(user_fn) = idx_fn(scope, lctx, 0) else {
        return;
    };
    let Some(proxy) = lctx.get_index(scope, 1) else {
        return;
    };
    if let Some(r) = user_fn.call(scope, proxy, &[args.get(0)]) {
        rv.set(r);
    }
});

struct ElCtx<'s> {
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    real_el: Local<'s, v8::Object>,
    proto: Local<'s, v8::Value>,
    fn_wraps: Local<'s, v8::Object>,
    proxy_val: Local<'s, v8::Value>,
}

fn unpack_el_ctx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el_ctx: Local<'_, v8::Array>,
) -> Option<ElCtx<'s>> {
    let ms = idx_arr(scope, el_ctx, 0)?;
    let w = idx_arr(scope, el_ctx, 1)?;
    let real_el = idx_obj(scope, el_ctx, 2)?;
    let proto = el_ctx.get_index(scope, 3)?;
    let fn_wraps = idx_obj(scope, el_ctx, 4)?;
    let proxy_val = el_ctx.get_index(scope, 5)?;
    Some(ElCtx {
        ms,
        w,
        real_el,
        proto,
        fn_wraps,
        proxy_val,
    })
}

webidl_cb!(pub(super) fn cb_el_method_call(scope, global, args, mut rv) {
    let Some(mctx) = as_arr(args.data()) else {
        return;
    };
    let Some(el_arr) = idx_arr(scope, mctx, 0) else {
        return;
    };
    let Some(method_fn) = idx_fn(scope, mctx, 1) else {
        return;
    };
    let Some(p) = mctx.get_index(scope, 2) else {
        return;
    };
    let Some(ec) = unpack_el_ctx(scope, el_arr) else {
        return;
    };

    let argc = args.length();
    let mut call_args = Vec::with_capacity(argc.max(0) as usize);
    for i in 0..argc {
        call_args.push(unwrap_val(scope, ec.ms, args.get(i)));
    }

    if p.is_string() {
        let ps = p.to_rust_string_lossy(scope);
        if ps == "addEventListener" {
            if let Some(user_fn) = call_args.get(1).copied().and_then(as_fn) {
                let wrapped = match wm_get(scope, ec.fn_wraps, user_fn.into()).and_then(as_fn) {
                    Some(existing) => existing,
                    None => {
                        let lctx =
                            v8::Array::new_with_elements(scope, &[user_fn.into(), ec.proxy_val]);
                        if let Some(wf) =
                            make_native_fn(scope, cb_el_listener_wrap, "", 1, Some(lctx.into()))
                        {
                            def_orig_listener(scope, wf, user_fn.into());
                            wm_set(scope, ec.fn_wraps, user_fn.into(), wf.into());
                            wf
                        } else {
                            user_fn
                        }
                    }
                };
                call_args[1] = wrapped.into();
            }
        } else if ps == "removeEventListener" {
            if let Some(user_fn) = call_args.get(1).copied().and_then(as_fn) {
                if let Some(wrapped) =
                    wm_get(scope, ec.fn_wraps, user_fn.into()).filter(|v| !v.is_undefined())
                {
                    call_args[1] = wrapped;
                }
            }
        }
    }

    if let Some(r) = method_fn.call(scope, ec.real_el.into(), &call_args) {
        rv.set(maybe_wrap_element(scope, global, ec.ms, ec.w, r));
    }
});

webidl_cb!(pub(super) fn cb_el_proxy_get(scope, global, args, mut rv) {
    let Some(el_arr) = as_arr(args.data()) else {
        return;
    };
    let Some(t) = as_obj(args.get(0)) else {
        return;
    };
    let p = args.get(1);
    if has_own(scope, t, p) {
        if let Some(v) = t.get(scope, p) {
            rv.set(v);
        }
        return;
    }
    let Some(ec) = unpack_el_ctx(scope, el_arr) else {
        return;
    };
    let Some(d) = find_proto_desc(scope, ec.ms, ec.proto, p) else {
        rv.set_undefined();
        return;
    };
    if let Some(getter) = prop_fn(scope, d, "get") {
        if let Some(v) = getter.call(scope, ec.real_el.into(), &[]) {
            rv.set(maybe_wrap_element(scope, global, ec.ms, ec.w, v));
        }
        return;
    }
    let Some(dval) = get_prop(scope, d, "value") else {
        rv.set_undefined();
        return;
    };
    if let Some(method_fn) = as_fn(dval) {
        let mctx = v8::Array::new_with_elements(scope, &[el_arr.into(), method_fn.into(), p]);
        if let Some(f) = make_native_fn(scope, cb_el_method_call, "", 0, Some(mctx.into())) {
            rv.set(f.into());
        }
        return;
    }
    rv.set(dval);
});

webidl_cb!(pub(super) fn cb_el_proxy_set(scope, args, mut rv) {
    let Some(el_arr) = as_arr(args.data()) else {
        return;
    };
    let Some(ec) = unpack_el_ctx(scope, el_arr) else {
        return;
    };
    let Some(t) = as_obj(args.get(0)) else {
        return;
    };
    let p = args.get(1);
    let v = args.get(2);
    if let Some(d) = find_proto_desc(scope, ec.ms, ec.proto, p) {
        if let Some(setter) = prop_fn(scope, d, "set") {
            let uv = unwrap_val(scope, ec.ms, v);
            if setter.call(scope, ec.real_el.into(), &[uv]).is_none() {
                return;
            }
            rv.set_bool(true);
            return;
        }
    }
    let _ = t.set(scope, p, v);
    rv.set_bool(true);
});

webidl_cb!(pub(super) fn cb_el_proxy_get_proto(scope, args, mut rv) {
    if let Some(el_ctx) = as_arr(args.data()) {
        if let Some(proto) = el_ctx.get_index(scope, 3) {
            rv.set(proto);
            return;
        }
    }
    rv.set_null();
});

fn wrap_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    real_val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let real_el = match prep_wrap(scope, ms, w, real_val) {
        Ok(o) => o,
        Err(v) => return v,
    };
    let proto = real_el
        .get_prototype(scope)
        .unwrap_or_else(|| v8::null(scope).into());
    let target = obj_with_proto(scope, proto);
    let Some(fn_wraps) = new_wm_from_ms(scope, ms) else {
        return real_val;
    };
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let el_ctx = v8::Array::new_with_elements(
        scope,
        &[
            ms.into(),
            w.into(),
            real_el.into(),
            proto,
            fn_wraps.into(),
            undef,
        ],
    );

    let handler = v8::Object::new(scope);
    if let Some(f) = make_native_fn(scope, cb_el_proxy_get, "get", 3, Some(el_ctx.into())) {
        set_prop(scope, handler, "get", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_el_proxy_set, "set", 3, Some(el_ctx.into())) {
        set_prop(scope, handler, "set", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_el_proxy_get_proto,
        "getPrototypeOf",
        1,
        Some(el_ctx.into()),
    ) {
        set_prop(scope, handler, "getPrototypeOf", f.into());
    }
    let Some(proxy) = v8::Proxy::new(scope, target, handler) else {
        return real_val;
    };
    el_ctx.set_index(scope, 5, proxy.into());
    record_wrapper(scope, ms, w, real_el, proxy.into());
    proxy.into()
}

// ============================================================================
// Cross-world Event view wrapper
// ============================================================================

webidl_cb!(pub(super) fn cb_ev_view_op(scope, global, args, mut rv) {
    let Some(ctx) = as_arr(args.data()) else {
        return;
    };
    let Some(ms) = idx_arr(scope, ctx, 0) else {
        return;
    };
    let op = idx_i32(scope, ctx, 3).unwrap_or(-1);
    match op {
        0 => {
            if let Some(v) = idx_obj(scope, ctx, 1)
                .and_then(|ev| event::state_of(scope, ev))
                .and_then(|st| st.get_index(scope, event::S_PHASE))
            {
                rv.set(v);
            } else {
                rv.set_undefined();
            }
        }
        1 => {
            let dp = idx_obj(scope, ctx, 1)
                .and_then(|ev| event::state_of(scope, ev))
                .and_then(|st| st.get_index(scope, event::S_PREVENTED))
                .is_some_and(|v| v.boolean_value(scope));
            rv.set_bool(dp);
        }
        2 => {
            if let Some(world_nav) = ctx.get_index(scope, 2) {
                rv.set(v8::Array::new_with_elements(scope, &[world_nav]).into());
            }
        }
        3..=5 => {
            let slot = match op {
                3 => MS_ORIG_EV_PREVENT,
                4 => MS_ORIG_EV_STOP,
                _ => MS_ORIG_EV_STOP_IMM,
            };
            if let Some(ev) = idx_obj(scope, ctx, 1) {
                call_slot_rv(scope, ms, slot, ev, &[], &mut rv);
            }
        }
        6 | 7 => {
            let mname = if op == 6 { "intercept" } else { "scroll" };
            if let Some(ev) = idx_obj(scope, ctx, 1) {
                if let Some(f) = prop_fn(scope, ev, mname) {
                    let one = [args.get(0)];
                    let call_args: &[Local<v8::Value>] = if op == 6 { &one } else { &[] };
                    if let Some(r) = f.call(scope, ev.into(), call_args) {
                        rv.set(r);
                    }
                }
            }
        }
        8 | 9 => {
            let w_opt = idx_arr(scope, ctx, 1);
            let raw_opt = ctx.get_index(scope, 2);
            if let (Some(w), Some(raw)) = (w_opt, raw_opt) {
                if raw.boolean_value(scope) {
                    let wrapped = if op == 8 {
                        maybe_wrap_element(scope, global, ms, w, raw)
                    } else {
                        wrap_entry(scope, global, ms, w, raw)
                    };
                    rv.set(wrapped);
                    return;
                }
            }
            rv.set_null();
        }
        _ => {}
    }
});

fn wrap_event_for_world<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    real_ev_val: Local<'s, v8::Value>,
    world_nav: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Some(real_ev) = as_obj(real_ev_val) else {
        return real_ev_val;
    };
    let kind = if proto_chain_matches(scope, global, real_ev, "NavigateEvent") {
        "NavigateEvent"
    } else if proto_chain_matches(scope, global, real_ev, "NavigationCurrentEntryChangeEvent") {
        "NavigationCurrentEntryChangeEvent"
    } else if proto_chain_matches(scope, global, real_ev, "CustomEvent") {
        "CustomEvent"
    } else if proto_chain_matches(scope, global, real_ev, "ToggleEvent") {
        "ToggleEvent"
    } else {
        "Event"
    };
    let proto = get_proto(scope, global, kind).or_else(|| get_proto(scope, global, "Event"));
    let view = match proto {
        Some(p) => obj_with_proto(scope, p.into()),
        None => v8::Object::new(scope),
    };

    let st = event::state_of(scope, real_ev);
    let read_st = |scope: &mut v8::PinScope<'s, '_>, idx: u32| -> Local<'s, v8::Value> {
        st.and_then(|s| s.get_index(scope, idx))
            .unwrap_or_else(|| v8::undefined(scope).into())
    };
    let read_st_bool = |scope: &mut v8::PinScope<'s, '_>, idx: u32| -> Local<'s, v8::Value> {
        let b = st
            .and_then(|s| s.get_index(scope, idx))
            .is_some_and(|v| v.boolean_value(scope));
        v8::Boolean::new(scope, b).into()
    };

    let ty = read_st(scope, event::S_TYPE);
    let bubbles = read_st_bool(scope, event::S_BUBBLES);
    let cancelable = read_st_bool(scope, event::S_CANCELABLE);
    let composed = read_st_bool(scope, event::S_COMPOSED);
    let is_trusted = read_st_bool(scope, event::S_TRUSTED);
    let ts = read_st(scope, event::S_STAMP);

    for (name, val) in [
        ("type", ty),
        ("bubbles", bubbles),
        ("cancelable", cancelable),
        ("composed", composed),
        ("isTrusted", is_trusted),
        ("timeStamp", ts),
        ("target", world_nav),
        ("currentTarget", world_nav),
        ("srcElement", world_nav),
    ] {
        def_const_getter(scope, view, name, val);
    }
    let ev_base = [ms.into(), real_ev.into(), world_nav];
    def_op_getters(
        scope,
        view,
        cb_ev_view_op,
        &ev_base,
        &[("eventPhase", 0), ("defaultPrevented", 1)],
    );
    def_op_methods(
        scope,
        view,
        cb_ev_view_op,
        &ev_base,
        &[
            ("composedPath", "composedPath", 0, 2),
            ("preventDefault", "preventDefault", 0, 3),
            ("stopPropagation", "stopPropagation", 0, 4),
            ("stopImmediatePropagation", "stopImmediatePropagation", 0, 5),
        ],
    );

    match kind {
        "CustomEvent" => {
            let detail = read_st(scope, event::S_DETAIL);
            def_const_getter(scope, view, "detail", detail);
        }
        "ToggleEvent" => {
            let evx_s = prop_obj(scope, global, "_evx")
                .and_then(|wm| wm_get(scope, wm, real_ev.into()))
                .and_then(as_obj);
            let old_s = evx_s
                .and_then(|s| get_prop(scope, s, "oldState"))
                .unwrap_or_else(|| v8::undefined(scope).into());
            let new_s = evx_s
                .and_then(|s| get_prop(scope, s, "newState"))
                .unwrap_or_else(|| v8::undefined(scope).into());
            let raw_src = evx_s
                .and_then(|s| get_prop(scope, s, "source"))
                .unwrap_or_else(|| v8::undefined(scope).into());
            def_const_getter(scope, view, "oldState", old_s);
            def_const_getter(scope, view, "newState", new_s);
            def_op_getters(
                scope,
                view,
                cb_ev_view_op,
                &[ms.into(), w.into(), raw_src],
                &[("source", 8)],
            );
        }
        "NavigationCurrentEntryChangeEvent" => {
            let raw_from = own_data_prop(scope, global, real_ev, "from")
                .unwrap_or_else(|| v8::undefined(scope).into());
            let nav_type = own_data_prop(scope, global, real_ev, "navigationType")
                .unwrap_or_else(|| v8::undefined(scope).into());
            def_op_getters(
                scope,
                view,
                cb_ev_view_op,
                &[ms.into(), w.into(), raw_from],
                &[("from", 9)],
            );
            def_const_getter(scope, view, "navigationType", nav_type);
        }
        "NavigateEvent" => {
            let sym = nav_ev_fields_priv(scope);
            let slot_fields = real_ev.get_private(scope, sym).and_then(as_obj);
            let read_nf = |scope: &mut v8::PinScope<'s, '_>, k: &str| -> Local<'s, v8::Value> {
                slot_fields
                    .and_then(|sf| get_prop(scope, sf, k))
                    .or_else(|| own_data_prop(scope, global, real_ev, k))
                    .unwrap_or_else(|| v8::null(scope).into())
            };
            let read_nf_bool =
                |scope: &mut v8::PinScope<'s, '_>, k: &str| -> Local<'s, v8::Value> {
                    let b = read_nf(scope, k).boolean_value(scope);
                    v8::Boolean::new(scope, b).into()
                };
            let nav_type = read_nf(scope, "navigationType");
            let dest = read_nf(scope, "destination");
            let can_ic = read_nf_bool(scope, "canIntercept");
            let user_init = read_nf_bool(scope, "userInitiated");
            let hash_chg = read_nf_bool(scope, "hashChange");
            let raw_sig = read_nf(scope, "signal");
            let wrapped_sig = if raw_sig.boolean_value(scope) {
                wrap_signal(scope, global, ms, w, raw_sig)
            } else {
                v8::null(scope).into()
            };
            let raw_fd = read_nf(scope, "formData");
            let wrapped_fd = if raw_fd.boolean_value(scope) {
                wrap_form_data(scope, global, ms, w, raw_fd)
            } else {
                v8::null(scope).into()
            };
            let dl_req = read_nf(scope, "downloadRequest");
            let info_v = read_nf(scope, "info");
            let ua_vis = read_nf_bool(scope, "hasUAVisualTransition");
            let raw_src = read_nf(scope, "sourceElement");
            let wrapped_src = if raw_src.boolean_value(scope) {
                maybe_wrap_element(scope, global, ms, w, raw_src)
            } else {
                v8::null(scope).into()
            };

            for (name, val) in [
                ("navigationType", nav_type),
                ("destination", dest),
                ("canIntercept", can_ic),
                ("userInitiated", user_init),
                ("hashChange", hash_chg),
                ("signal", wrapped_sig),
                ("formData", wrapped_fd),
                ("downloadRequest", dl_req),
                ("info", info_v),
                ("hasUAVisualTransition", ua_vis),
                ("sourceElement", wrapped_src),
            ] {
                def_const_getter(scope, view, name, val);
            }
            def_op_methods(
                scope,
                view,
                cb_ev_view_op,
                &ev_base,
                &[("intercept", "intercept", 1, 6), ("scroll", "scroll", 0, 7)],
            );
        }
        _ => {}
    }

    view.into()
}

// ============================================================================
// Cross-world Navigation listener & Navigation wrapper
// ============================================================================

webidl_cb!(pub(super) fn cb_wrapped_listener(scope, global, args, mut rv) {
    let Some((ms, w)) = unpack_ms_w(scope, args.data()) else {
        return;
    };
    let Some(lctx) = as_arr(args.data()) else {
        return;
    };
    let Some(world_nav) = lctx.get_index(scope, 2) else {
        return;
    };
    let Some(listener) = lctx.get_index(scope, 3) else {
        return;
    };
    let Some(w_id) = w.get_index(scope, W_ID) else {
        return;
    };
    let ev = args.get(0);

    let top = idx_arr(scope, ms, MS_DISPATCH_STACK).and_then(|s| {
        let len = s.length();
        if len > 0 {
            s.get_index(scope, len - 1).and_then(as_arr)
        } else {
            None
        }
    });
    let same_world = top.is_some_and(|t| {
        t.get_index(scope, 1).is_some_and(|e| e.strict_equals(ev))
            && t.get_index(scope, 0)
                .is_some_and(|sw| sw.strict_equals(w_id))
    });

    let arg_ev = if same_world {
        if let Some(ev_obj) = as_obj(ev) {
            let path = v8::Array::new_with_elements(scope, &[world_nav]);
            set_event_target(scope, ev_obj, world_nav, world_nav, path.into());
        }
        ev
    } else {
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        let w_is_main = w_id.strict_equals(zero);
        let top_is_main_or_none = top.is_none_or(|t| {
            t.get_index(scope, 0)
                .is_some_and(|sw| sw.strict_equals(zero))
        });
        if w_is_main && top_is_main_or_none {
            ev
        } else {
            wrap_event_for_world(scope, global, ms, w, ev, world_nav)
        }
    };

    let (call_res, caught_ex) = {
        v8::tc_scope!(let tc, scope);
        let res = if let Some(lfn) = as_fn(listener) {
            lfn.call(tc, world_nav, &[arg_ev])
        } else if let Some(lobj) = as_obj(listener) {
            match get_prop(tc, lobj, "handleEvent") {
                Some(hf_v) => {
                    if let Some(hf) = as_fn(hf_v) {
                        hf.call(tc, lobj.into(), &[arg_ev])
                    } else {
                        throw_type_error(tc, "listener.handleEvent is not a function");
                        None
                    }
                }
                None => None,
            }
        } else {
            None
        };
        let ex = if tc.has_caught() && tc.can_continue() {
            let e = tc.exception();
            tc.reset();
            e
        } else {
            None
        };
        (res, ex)
    };

    if same_world {
        if let (Some(ev_obj), Some(real_nav)) = (as_obj(ev), ms.get_index(scope, MS_REAL_NAV)) {
            let path = v8::Array::new_with_elements(scope, &[real_nav]);
            set_event_target(scope, ev_obj, real_nav, real_nav, path.into());
        }
    }

    if let Some(ex) = caught_ex {
        scope.throw_exception(ex);
        return;
    }
    if let Some(r) = call_res {
        rv.set(r);
    }
});

fn make_wrapped_listener<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    world_nav: Local<'s, v8::Value>,
    listener: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let is_callable = listener.is_function()
        || (is_non_fn_obj(listener)
            && as_obj(listener)
                .and_then(|o| prop_fn(scope, o, "handleEvent"))
                .is_some());
    if !is_callable {
        return listener;
    }
    let Some(lw) = idx_obj(scope, w, W_LISTENER_WRAPS) else {
        return listener;
    };
    if let Some(existing) = wm_get(scope, lw, listener).filter(|v| !v.is_undefined()) {
        return existing;
    }
    let lctx = v8::Array::new_with_elements(scope, &[ms.into(), w.into(), world_nav, listener]);
    let Some(disp) = make_native_fn(scope, cb_wrapped_listener, "", 1, Some(lctx.into())) else {
        return listener;
    };
    def_orig_listener(scope, disp, listener);
    wm_set(scope, lw, listener, disp.into());
    disp.into()
}

webidl_cb!(pub(super) fn cb_nav_op(scope, global, args, mut rv) {
    let Some((ms, w, world_nav_obj, op)) = unpack_ms_w_obj_op(scope, args.data()) else {
        return;
    };
    let Some(real_nav) = idx_obj(scope, ms, MS_REAL_NAV) else {
        return;
    };
    let world_nav: Local<v8::Value> = world_nav_obj.into();
    match op {
        0 => {
            let cur = if let Some(getter) = idx_fn(scope, ms, MS_ORIG_NAV_CUR_GET) {
                getter.call(scope, real_nav.into(), &[])
            } else {
                get_prop(scope, real_nav, "currentEntry")
            };
            let Some(cur_v) = cur else {
                return;
            };
            if cur_v.boolean_value(scope) {
                rv.set(wrap_entry(scope, global, ms, w, cur_v));
            } else {
                rv.set_null();
            }
        }
        1 => {
            if let Some(arr_v) = idx_fn(scope, ms, MS_ORIG_NAV_ENTRIES)
                .and_then(|f| f.call(scope, real_nav.into(), &[]))
            {
                if let Some(arr) = as_arr(arr_v) {
                    let len = arr.length();
                    let out = v8::Array::new(scope, len as i32);
                    for i in 0..len {
                        if let Some(el) = arr.get_index(scope, i) {
                            let wrapped = wrap_entry(scope, global, ms, w, el);
                            out.set_index(scope, i, wrapped);
                        }
                    }
                    rv.set(out.into());
                } else {
                    rv.set(arr_v);
                }
            }
        }
        2 | 4 | 6 | 7 => {
            let slot = match op {
                2 => MS_ORIG_NAV_UPD,
                4 => MS_ORIG_NAV_RELOAD,
                6 => MS_ORIG_NAV_BACK,
                _ => MS_ORIG_NAV_FWD,
            };
            call_slot_rv(scope, ms, slot, real_nav, &[args.get(0)], &mut rv);
        }
        3 | 5 => {
            let slot = if op == 3 {
                MS_ORIG_NAV_NAVIGATE
            } else {
                MS_ORIG_NAV_TRAVERSE
            };
            call_slot_rv(
                scope,
                ms,
                slot,
                real_nav,
                &[args.get(0), args.get(1)],
                &mut rv,
            );
        }
        8..=10 => {
            let prop = match op {
                8 => "canGoBack",
                9 => "canGoForward",
                _ => "transition",
            };
            if let Some(v) = get_prop(scope, real_nav, prop) {
                rv.set(v);
            }
        }
        11 => {
            let wrapped = make_wrapped_listener(scope, ms, w, world_nav, args.get(1));
            let call_args = [args.get(0), wrapped, args.get(2)];
            call_slot_rv(scope, ms, MS_ORIG_NAV_ADD, real_nav, &call_args, &mut rv);
        }
        12 => {
            let listener = args.get(1);
            let wrapped = idx_obj(scope, w, W_LISTENER_WRAPS)
                .and_then(|lw| wm_get(scope, lw, listener))
                .filter(|v| !v.is_undefined())
                .unwrap_or(listener);
            let call_args = [args.get(0), wrapped, args.get(2)];
            call_slot_rv(scope, ms, MS_ORIG_NAV_REM, real_nav, &call_args, &mut rv);
        }
        13 => {
            let ev = args.get(0);
            let Some(stack) = idx_arr(scope, ms, MS_DISPATCH_STACK) else {
                return;
            };
            let Some(w_id) = w.get_index(scope, W_ID) else {
                return;
            };
            let entry = v8::Array::new_with_elements(scope, &[w_id, ev]);
            let old_len = stack.length();
            stack.set_index(scope, old_len, entry.into());

            let (res, caught_ex) = {
                v8::tc_scope!(let tc, scope);
                let r = idx_fn(tc, ms, MS_ORIG_NAV_DISP)
                    .and_then(|f| f.call(tc, real_nav.into(), &[ev]));
                let ex = if tc.has_caught() && tc.can_continue() {
                    let e = tc.exception();
                    tc.reset();
                    e
                } else {
                    None
                };
                (r, ex)
            };

            let undef: Local<v8::Value> = v8::undefined(scope).into();
            stack.set_index(scope, old_len, undef);
            let new_len = v8::Integer::new_from_unsigned(scope, old_len);
            set_prop(scope, stack.into(), "length", new_len.into());

            if let Some(ex) = caught_ex {
                scope.throw_exception(ex);
                return;
            }
            if let Some(r) = res {
                rv.set(r);
            }
        }
        _ => {}
    }
});

pub(super) fn install_nav_et_methods<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    world_nav: Local<'s, v8::Object>,
) {
    let base = [ms.into(), w.into(), world_nav.into()];
    def_op_methods(
        scope,
        world_nav,
        cb_nav_op,
        &base,
        &[
            ("addEventListener", "addEventListener", 3, 11),
            ("removeEventListener", "removeEventListener", 3, 12),
            ("dispatchEvent", "dispatchEvent", 1, 13),
        ],
    );
}

pub(super) fn create_world_nav<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(existing) = w.get_index(scope, W_NAV).filter(|v| !v.is_null()) {
        return Some(existing);
    }
    let nav = obj_with_global_proto(scope, global, "Navigation");
    let base = [ms.into(), w.into(), nav.into()];
    def_op_getters(
        scope,
        nav,
        cb_nav_op,
        &base,
        &[
            ("currentEntry", 0),
            ("canGoBack", 8),
            ("canGoForward", 9),
            ("transition", 10),
        ],
    );
    def_op_methods(
        scope,
        nav,
        cb_nav_op,
        &base,
        &[
            ("entries", "entries", 0, 1),
            ("updateCurrentEntry", "updateCurrentEntry", 1, 2),
            ("navigate", "navigate", 2, 3),
            ("reload", "reload", 1, 4),
            ("traverseTo", "traverseTo", 2, 5),
            ("back", "back", 1, 6),
            ("forward", "forward", 1, 7),
        ],
    );
    install_nav_et_methods(scope, ms, w, nav);
    w.set_index(scope, W_NAV, nav.into());
    Some(nav.into())
}
