//! Native V8 callbacks for worker-scoped `Request`, `fetch`, `XMLHttpRequest`,
//! `WebSocket`, nested `Worker`, and `MessageChannel` wrappers (replaces the
//! 286-line `new Function` JS blob in `worker_net_d1m.rs`).

use super::worker_core::call_method;
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_fn, idx_obj, idx_str_lossy, priv_get_fn, prop_arr, prop_bool, prop_fn,
    prop_obj, prop_str, set_prop_bool, webidl_cb,
};
use crate::webidl::dom::dom_wrap_sel::{def_acc_data, mk_ctor, mk_fn};
use crate::webidl::dom::event_hooks::is_instance_of_ctor;
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use v8::{Local, PropertyAttribute};

// Shared helper: read `String((surf.location && surf.location.href) || '')`.
fn worker_base(scope: &mut v8::PinScope<'_, '_>, surf: Local<'_, v8::Object>) -> String {
    prop_obj(scope, surf, "location")
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn resolve_against_worker(
    scope: &mut v8::PinScope<'_, '_>,
    surf: Local<'_, v8::Object>,
    url_ctor_opt: Option<Local<'_, v8::Function>>,
    raw: Local<'_, v8::Value>,
) -> String {
    let s = raw.to_rust_string_lossy(scope);
    let Some(url_ctor) = url_ctor_opt else {
        return s;
    };
    let wb = worker_base(scope, surf);
    if wb.is_empty() {
        return s;
    }
    v8::tc_scope!(let tc, scope);
    let sv = v8_str(tc, &s);
    let wbv = v8_str(tc, &wb);
    let resolved = url_ctor
        .new_instance(tc, &[sv.into(), wbv.into()])
        .and_then(|u| get_prop(tc, u, "href"))
        .map(|v| v.to_rust_string_lossy(tc));
    if tc.has_caught() {
        tc.reset();
        return s;
    }
    resolved.unwrap_or(s)
}

fn reflect_construct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    orig_ctor: Local<'_, v8::Function>,
    args: &[Local<'_, v8::Value>],
    new_target: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let reflect = prop_obj(scope, global, "Reflect")?;
    let arr = v8::Array::new(scope, args.len() as i32);
    for (i, a) in args.iter().enumerate() {
        let _ = arr.set_index(scope, i as u32, *a);
    }
    call_method(
        scope,
        reflect,
        "construct",
        &[orig_ctor.into(), arr.into(), new_target],
    )
}

fn promise_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let prom = prop_obj(scope, global, "Promise")?;
    call_method(scope, prom, "reject", &[err])
}

fn wire_wrapped_ctor_proto(
    scope: &mut v8::PinScope<'_, '_>,
    wrapped: Local<'_, v8::Function>,
    proto: Local<'_, v8::Value>,
    orig_ctor: Local<'_, v8::Function>,
) {
    let pk = v8_str(scope, "prototype");
    let _ = wrapped.define_own_property(
        scope,
        pk.into(),
        proto,
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    v8::tc_scope!(let tc, scope);
    let target_proto = orig_ctor
        .get_prototype(tc)
        .unwrap_or_else(|| orig_ctor.into());
    let _ = wrapped.set_prototype(tc, target_proto);
    if tc.has_caught() {
        tc.reset();
    }
}

fn check_surf_worker_csp(
    scope: &mut v8::PinScope<'_, '_>,
    surf: Local<'_, v8::Object>,
    kind: &str,
    target_url: &str,
) -> bool {
    let Some(chk) = priv_get_fn(scope, surf, b"diting#g:checkWorkerCsp") else {
        return true;
    };
    let kv = v8_str(scope, kind);
    let uv = v8_str(scope, target_url);
    chk.call(scope, surf.into(), &[kv.into(), uv.into()])
        .is_none_or(|v| v.boolean_value(scope))
}

// ---------------------------------------------------------------------------
// 1. surf.Request
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_worker_request_ctor(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let surf = idx_obj(scope, pack, 0)?;
    let orig_req = idx_fn(scope, pack, 1)?;
    let url_ctor = idx_fn(scope, pack, 2)?;
    let nt = args.new_target();
    if nt.is_undefined() {
        let mut raw = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            raw.push(args.get(i));
        }
        rv_opt(&mut rv, orig_req.call(scope, args.this().into(), &raw));
        return None;
    }
    let mut target = args.get(0);
    if args.length() >= 1 && !is_instance_of_ctor(scope, target, orig_req.into()) {
        let wb = worker_base(scope, surf);
        if !wb.is_empty() {
            let s = target.to_string(scope)?;
            let wbv = v8_str(scope, &wb);
            let u = url_ctor.new_instance(scope, &[s.into(), wbv.into()])?;
            if let Some(href) = get_prop(scope, u, "href") {
                target = href;
            }
        }
    }
    let fwd: Vec<Local<v8::Value>> = if args.length() >= 2 {
        vec![target, args.get(1)]
    } else if args.length() >= 1 {
        vec![target]
    } else {
        vec![]
    };
    rv_opt(&mut rv, reflect_construct(scope, global, orig_req, &fwd, nt));
});

// ---------------------------------------------------------------------------
// 2. surf.fetch
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_worker_fetch(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let surf = idx_obj(scope, pack, 0)?;
    let this_v: Local<v8::Value> = args.this().into();
    let is_valid_this = this_v.is_null_or_undefined()
        || this_v.strict_equals(global.into())
        || this_v.strict_equals(surf.into())
        || (!surf.strict_equals(global.into())
            && as_obj(this_v).is_some_and(|o| {
                get_prop(scope, o, "self").is_some_and(|s| s.strict_equals(this_v))
            }));
    if !is_valid_this {
        let m = v8_str(scope, "Illegal invocation");
        let te = v8::Exception::type_error(scope, m);
        rv_opt(&mut rv, promise_reject(scope, global, te));
        return None;
    }
    let orig_fetch = idx_fn(scope, pack, 1)?;
    let orig_req = idx_fn(scope, pack, 2);
    let url_ctor = idx_fn(scope, pack, 3);
    let headers_ctor = idx_fn(scope, pack, 4);
    let wid = idx_str_lossy(scope, pack, 5).unwrap_or_default();

    if args.length() < 1 {
        rv_opt(&mut rv, orig_fetch.call(scope, global.into(), &[]));
        return None;
    }
    let input = args.get(0);
    let init = args.get(1);
    let mut target = input;
    let is_req = orig_req.is_some_and(|c| is_instance_of_ctor(scope, input, c.into()));
    if !is_req {
        if let Some(uc) = url_ctor {
            let wb = worker_base(scope, surf);
            if !wb.is_empty() {
                let resolved: Result<Local<v8::Value>, Local<v8::Value>> = {
                    v8::tc_scope!(let tc, scope);
                    let res = input.to_string(tc).and_then(|s| {
                        let wbv = v8_str(tc, &wb);
                        uc.new_instance(tc, &[s.into(), wbv.into()])
                            .and_then(|u| get_prop(tc, u, "href"))
                    });
                    if tc.has_caught() {
                        let ex = tc.exception().unwrap_or_else(|| {
                            let m = v8_str(tc, "Invalid URL");
                            v8::Exception::type_error(tc, m)
                        });
                        tc.reset();
                        Err(ex)
                    } else {
                        Ok(res.unwrap_or(target))
                    }
                };
                match resolved {
                    Ok(v) => target = v,
                    Err(err) => {
                        rv_opt(&mut rv, promise_reject(scope, global, err));
                        return None;
                    }
                }
            }
        }
    }
    let next = v8::Object::new(scope);
    if init.boolean_value(scope) {
        if let Some(obj_ctor) = prop_obj(scope, global, "Object") {
            let _ = call_method(scope, obj_ctor, "assign", &[next.into(), init]);
        }
    }
    crate::webidl::core::v8_util::set_priv_bool(scope, next, crate::webidl::core::v8_util::PRIV_FETCH_SKIP_DOC_CSP, true);
    if !wid.is_empty() {
        let wv = v8_str(scope, &wid);
        crate::webidl::core::v8_util::set_priv_val(scope, next, crate::webidl::core::v8_util::PRIV_FETCH_WORKER_WID, wv.into());
    }
    let target_url_str = if is_req {
        as_obj(input)
            .and_then(|o| get_prop(scope, o, "url"))
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
    } else if target.boolean_value(scope) {
        target.to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let skip_worker_csp = as_obj(init).is_some_and(|io| {
        crate::webidl::core::v8_util::get_priv_bool(
            scope,
            io,
            crate::webidl::core::v8_util::PRIV_FETCH_SKIP_DOC_CSP,
        )
    });
    if !skip_worker_csp
        && !target_url_str.is_empty()
        && !check_surf_worker_csp(scope, surf, "connect", &target_url_str)
    {
        let m = v8_str(
            scope,
            "Failed to fetch: Refused to connect because it violates Content Security Policy",
        );
        let te = v8::Exception::type_error(scope, m);
        rv_opt(&mut rv, promise_reject(scope, global, te));
        return None;
    }
    let wb_now = worker_base(scope, surf);
    if wb_now
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"))
    {
        crate::webidl::core::v8_util::set_priv_bool(scope, next, crate::webidl::core::v8_util::PRIV_FETCH_WORKER_OPAQUE, true);
    }
    if !wid.is_empty() {
        let base_h = as_obj(init)
            .and_then(|io| get_prop(scope, io, "headers"))
            .filter(|v| v.boolean_value(scope))
            .or_else(|| {
                as_obj(target)
                    .and_then(|to| get_prop(scope, to, "headers"))
                    .filter(|v| v.boolean_value(scope))
            });
        let wk = v8_str(scope, "__diting_worker_wid");
        let wv = v8_str(scope, &wid);
        if let Some(hc) = headers_ctor {
            let h_opt = match base_h {
                Some(bh) => hc.new_instance(scope, &[bh]),
                None => hc.new_instance(scope, &[]),
            };
            if let Some(h) = h_opt {
                let _ = call_method(scope, h, "set", &[wk.into(), wv.into()]);
                set_prop(scope, next, "headers", h.into());
            }
        } else {
            let h = v8::Object::new(scope);
            if let Some(bh) = base_h {
                if let Some(obj_ctor) = prop_obj(scope, global, "Object") {
                    let _ = call_method(scope, obj_ctor, "assign", &[h.into(), bh]);
                }
            }
            set_prop(scope, h, "__diting_worker_wid", wv.into());
            set_prop(scope, next, "headers", h.into());
        }
    }
    rv_opt(&mut rv, orig_fetch.call(scope, global.into(), &[target, next.into()]));
});

// ---------------------------------------------------------------------------
// 3. surf.XMLHttpRequest
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_xhr_csp_fail_task(scope, global, args) -> Option<()> {
    let xhr = as_obj(args.data())?;
    let ev_ctor = prop_fn(scope, global, "Event")?;
    v8::tc_scope!(let tc, scope);
    for name in ["error", "loadend"] {
        let nv = v8_str(tc, name);
        if let Some(ev) = ev_ctor.new_instance(tc, &[nv.into()]) {
            let _ = call_method(tc, xhr, "dispatchEvent", &[ev.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
});

webidl_cb!(fn cb_worker_xhr_open(scope, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let surf = idx_obj(scope, pack, 0)?;
    let orig_open = idx_fn(scope, pack, 1)?;
    let url_ctor = idx_fn(scope, pack, 2);
    let mut fwd = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        fwd.push(args.get(i));
    }
    if fwd.len() >= 2 {
        let resolved = resolve_against_worker(scope, surf, url_ctor, fwd[1]);
        let rv_str = v8_str(scope, &resolved);
        fwd[1] = rv_str.into();
        let this = args.this();
        set_prop(scope, this, "__diting_xhrUrl", rv_str.into());
        let is_async = fwd.len() < 3 || fwd[2].boolean_value(scope);
        set_prop_bool(scope, this, "__diting_xhrAsync", is_async);
    }
    rv_opt(&mut rv, orig_open.call(scope, args.this().into(), &fwd));
});

webidl_cb!(fn cb_worker_xhr_send(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let surf = idx_obj(scope, pack, 0)?;
    let orig_send = idx_fn(scope, pack, 1)?;
    let this = args.this();
    if let Some(u) = prop_str(scope, this, "__diting_xhrUrl").filter(|s| !s.is_empty()) {
        if !check_surf_worker_csp(scope, surf, "connect", &u) {
            let is_sync = get_prop(scope, this, "__diting_xhrAsync")
                .is_some_and(|v| v.is_boolean() && !v.boolean_value(scope));
            if is_sync {
                crate::webidl::core::convert::throw_dom_exception(
                    scope,
                    "Failed to execute 'send' on 'XMLHttpRequest': Refused to connect because it violates Content Security Policy",
                    "NetworkError",
                );
                return None;
            }
            if let Some(st) = prop_fn(scope, global, "setTimeout") {
                let task = mk_fn(scope, cb_xhr_csp_fail_task, "", 0, this.into());
                let z = v8::Integer::new(scope, 0);
                let _ = st.call(scope, global.into(), &[task.into(), z.into()]);
            }
            return None;
        }
    }
    let mut fwd = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        fwd.push(args.get(i));
    }
    rv_opt(&mut rv, orig_send.call(scope, this.into(), &fwd));
});

webidl_cb!(fn cb_worker_xhr_response_type_get(scope, args, mut rv) {
    if let Some(orig_get) = as_arr(args.data()).and_then(|p| idx_fn(scope, p, 0)) {
        rv_opt(&mut rv, orig_get.call(scope, args.this().into(), &[]));
    }
});

webidl_cb!(fn cb_worker_xhr_response_type_set(scope, args) -> Option<()> {
    let val = args.get(0);
    let s = val.to_string(scope)?;
    if s.to_rust_string_lossy(scope) == "document" {
        return None;
    }
    if let Some(orig_set) = as_arr(args.data()).and_then(|p| idx_fn(scope, p, 1)) {
        let _ = orig_set.call(scope, args.this().into(), &[val]);
    }
});

webidl_cb!(fn cb_worker_xhr_ctor(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let orig_xhr = idx_fn(scope, pack, 0)?;
    let wid = idx_str_lossy(scope, pack, 1).unwrap_or_default();
    let mut fwd = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        fwd.push(args.get(i));
    }
    let nt = args.new_target();
    if nt.is_undefined() {
        rv_opt(&mut rv, orig_xhr.call(scope, args.this().into(), &fwd));
        return None;
    }
    let xhr_val = reflect_construct(scope, global, orig_xhr, &fwd, nt)?;
    if let Some(xhr) = as_obj(xhr_val) {
        crate::webidl::core::v8_util::set_priv_bool(scope, xhr, crate::webidl::core::v8_util::PRIV_XHR_IS_WORKER, true);
        if !wid.is_empty() {
            let wv = v8_str(scope, &wid);
            crate::webidl::core::v8_util::set_priv_val(
                scope,
                xhr,
                crate::webidl::core::v8_util::PRIV_XHR_WORKER_WID,
                wv.into(),
            );
            v8::tc_scope!(let tc, scope);
            let wk = v8_str(tc, "__diting_worker_wid");
            let ok = xhr
                .define_own_property(
                    tc,
                    wk.into(),
                    wv.into(),
                    PropertyAttribute::DONT_ENUM | PropertyAttribute::READ_ONLY,
                )
                .unwrap_or(false);
            if tc.has_caught() {
                tc.reset();
            }
            if !ok {
                set_prop(tc, xhr, "__diting_worker_wid", wv.into());
            }
        }
    }
    rv.set(xhr_val);
});

fn install_worker_xhr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    surf: Local<'_, v8::Object>,
    orig_xhr: Local<'_, v8::Function>,
    url_ctor: Option<Local<'_, v8::Function>>,
    wid: &str,
) {
    let orig_xhret_proto = prop_obj(scope, surf, "XMLHttpRequestEventTarget")
        .or_else(|| prop_obj(scope, global, "XMLHttpRequestEventTarget"))
        .and_then(|c| get_prop(scope, c, "prototype"))
        .or_else(|| prop_obj(scope, global, "Object").and_then(|o| get_prop(scope, o, "prototype")))
        .unwrap_or_else(|| v8::null(scope).into());
    let Some(obj_ctor) = prop_obj(scope, global, "Object") else {
        return;
    };
    let Some(worker_proto) =
        call_method(scope, obj_ctor, "create", &[orig_xhret_proto]).and_then(as_obj)
    else {
        return;
    };
    if let Some(orig_proto) = get_prop(scope, orig_xhr.into(), "prototype").and_then(as_obj) {
        if let Some(reflect) = prop_obj(scope, global, "Reflect") {
            if let Some(keys) =
                call_method(scope, reflect, "ownKeys", &[orig_proto.into()]).and_then(as_arr)
            {
                let tr = v8::Boolean::new(scope, true);
                for i in 0..keys.length() {
                    let Some(k) = keys.get_index(scope, i) else {
                        continue;
                    };
                    if k.is_string() {
                        let ks = k.to_rust_string_lossy(scope);
                        if ks == "responseXML" || ks == "constructor" {
                            continue;
                        }
                    }
                    let Some(desc) = call_method(
                        scope,
                        obj_ctor,
                        "getOwnPropertyDescriptor",
                        &[orig_proto.into(), k],
                    )
                    .and_then(as_obj) else {
                        continue;
                    };
                    set_prop(scope, desc, "configurable", tr.into());
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(
                        tc,
                        obj_ctor,
                        "defineProperty",
                        &[worker_proto.into(), k, desc.into()],
                    );
                    if tc.has_caught() {
                        tc.reset();
                    }
                }
            }
        }
        if let Some(orig_open) = prop_fn(scope, orig_proto, "open") {
            let pack = v8::Array::new(scope, 3);
            let _ = pack.set_index(scope, 0, surf.into());
            let _ = pack.set_index(scope, 1, orig_open.into());
            let uv: Local<v8::Value> = url_ctor
                .map(Local::<v8::Value>::from)
                .unwrap_or_else(|| v8::null(scope).into());
            let _ = pack.set_index(scope, 2, uv);
            let f = mk_fn(scope, cb_worker_xhr_open, "open", 2, pack.into());
            v8::tc_scope!(let tc, scope);
            let k = v8_str(tc, "open");
            let _ =
                worker_proto.define_own_property(tc, k.into(), f.into(), PropertyAttribute::NONE);
            if tc.has_caught() {
                tc.reset();
            }
        }
        if let Some(orig_send) = prop_fn(scope, orig_proto, "send") {
            let pack = v8::Array::new(scope, 2);
            let _ = pack.set_index(scope, 0, surf.into());
            let _ = pack.set_index(scope, 1, orig_send.into());
            let f = mk_fn(scope, cb_worker_xhr_send, "send", 0, pack.into());
            v8::tc_scope!(let tc, scope);
            let k = v8_str(tc, "send");
            let _ =
                worker_proto.define_own_property(tc, k.into(), f.into(), PropertyAttribute::NONE);
            if tc.has_caught() {
                tc.reset();
            }
        }
        let type_k = v8_str(scope, "responseType");
        if let Some(td) = call_method(
            scope,
            obj_ctor,
            "getOwnPropertyDescriptor",
            &[orig_proto.into(), type_k.into()],
        )
        .and_then(as_obj)
        {
            if let (Some(tg), Some(ts)) = (prop_fn(scope, td, "get"), prop_fn(scope, td, "set")) {
                let pair = v8::Array::new(scope, 2);
                let _ = pair.set_index(scope, 0, tg.into());
                let _ = pair.set_index(scope, 1, ts.into());
                def_acc_data(
                    scope,
                    worker_proto,
                    "responseType",
                    cb_worker_xhr_response_type_get,
                    Some(cb_worker_xhr_response_type_set),
                    Some(pair.into()),
                );
            }
        }
    }
    let pack = v8::Array::new(scope, 2);
    let wv = v8_str(scope, wid);
    let _ = pack.set_index(scope, 0, orig_xhr.into());
    let _ = pack.set_index(scope, 1, wv.into());
    let wrapped = mk_ctor(scope, cb_worker_xhr_ctor, "XMLHttpRequest", 0, pack.into());
    {
        v8::tc_scope!(let tc, scope);
        let ck = v8_str(tc, "constructor");
        let _ = worker_proto.define_own_property(
            tc,
            ck.into(),
            wrapped.into(),
            PropertyAttribute::DONT_ENUM,
        );
        if tc.has_caught() {
            tc.reset();
        }
    }
    wire_wrapped_ctor_proto(scope, wrapped, worker_proto.into(), orig_xhr);
    for (cname, cval) in [
        ("UNSENT", 0),
        ("OPENED", 1),
        ("HEADERS_RECEIVED", 2),
        ("LOADING", 3),
        ("DONE", 4),
    ] {
        let ck = v8_str(scope, cname);
        let cv = v8::Integer::new(scope, cval);
        let attrs = PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE;
        let _ = wrapped.define_own_property(scope, ck.into(), cv.into(), attrs);
        let attrs2 = PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE;
        let _ = worker_proto.define_own_property(scope, ck.into(), cv.into(), attrs2);
    }
    set_prop(scope, surf, "XMLHttpRequest", wrapped.into());
}

// ---------------------------------------------------------------------------
// 4. surf.WebSocket
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_worker_ws_ctor(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let surf = idx_obj(scope, pack, 0)?;
    let orig_ws = idx_fn(scope, pack, 1)?;
    let url_ctor = idx_fn(scope, pack, 2);
    let mut fwd = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        fwd.push(args.get(i));
    }
    let nt = args.new_target();
    if nt.is_undefined() {
        rv_opt(&mut rv, orig_ws.call(scope, args.this().into(), &fwd));
        return None;
    }
    if !fwd.is_empty() {
        let mut resolved = resolve_against_worker(scope, surf, url_ctor, fwd[0]);
        if resolved
            .as_bytes()
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"http:"))
        {
            resolved = format!("ws:{}", &resolved[5..]);
        } else if resolved
            .as_bytes()
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"https:"))
        {
            resolved = format!("wss:{}", &resolved[6..]);
        }
        fwd[0] = v8_str(scope, &resolved).into();
        if !check_surf_worker_csp(scope, surf, "connect", &resolved) {
            crate::webidl::core::convert::throw_dom_exception(
                scope,
                &format!(
                    "Refused to connect to '{resolved}' because it violates Content Security Policy."
                ),
                "SecurityError",
            );
            return None;
        }
    }
    let ws_val = reflect_construct(scope, global, orig_ws, &fwd, nt)?;
    if let Some(ws) = as_obj(ws_val) {
        crate::webidl::core::v8_util::set_priv_bool(scope, ws, crate::webidl::core::v8_util::PRIV_WS_WORKER_FLAG, true);
    }
    rv.set(ws_val);
});

// ---------------------------------------------------------------------------
// 5. surf.Worker (nested) & surf.MessageChannel
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_worker_nested_ctor(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let surf = idx_obj(scope, pack, 0)?;
    let orig_worker = idx_fn(scope, pack, 1)?;
    let url_ctor = idx_fn(scope, pack, 2);
    let owner = idx_obj(scope, pack, 3);
    let mut fwd = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        fwd.push(args.get(i));
    }
    let nt = args.new_target();
    if nt.is_undefined() {
        rv_opt(&mut rv, orig_worker.call(scope, args.this().into(), &fwd));
        return None;
    }
    if !fwd.is_empty() {
        let is_tt_url = prop_obj(scope, global, "trustedTypes")
            .and_then(|tt| {
                prop_fn(scope, tt, "isScriptURL")
                    .and_then(|f| f.call(scope, tt.into(), &[fwd[0]]))
            })
            .is_some_and(|v| v.boolean_value(scope));
        let tt_active = prop_obj(scope, global, "_OPS")
            .and_then(|ops| {
                prop_fn(scope, ops, "op_csp_tt_sink_required")
                    .and_then(|f| f.call(scope, ops.into(), &[]))
            })
            .and_then(|v| v.int32_value(scope))
            .is_some_and(|n| n != 0);
        if !is_tt_url && !tt_active {
            let wb = worker_base(scope, surf);
            if !wb.is_empty() {
                if let Some(uc) = url_ctor {
                    let resolved = resolve_against_worker(scope, surf, Some(uc), fwd[0]);
                    fwd[0] = v8_str(scope, &resolved).into();
                }
            }
        }
    }
    let child_val = reflect_construct(scope, global, orig_worker, &fwd, nt)?;
    if let Some(own) = owner {
        let list = prop_arr(scope, own, "_childWorkers").unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            set_prop(scope, own, "_childWorkers", a.into());
            a
        });
        let idx = list.length();
        let _ = list.set_index(scope, idx, child_val);
        if prop_bool(scope, own, "_terminated") || prop_bool(scope, own, "_closed") {
            if let Some(co) = as_obj(child_val) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, co, "terminate", &[]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
        }
    }
    rv.set(child_val);
});

webidl_cb!(fn cb_worker_mc_ctor(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let orig_mc = idx_fn(scope, pack, 0)?;
    let owner = idx_obj(scope, pack, 1)?;
    let mut fwd = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        fwd.push(args.get(i));
    }
    let nt = {
        let raw_nt = args.new_target();
        if raw_nt.is_undefined() {
            orig_mc.into()
        } else {
            raw_nt
        }
    };
    let mc_val = reflect_construct(scope, global, orig_mc, &fwd, nt)?;
    let list = prop_arr(scope, owner, "_ownedPorts").unwrap_or_else(|| {
        let a = v8::Array::new(scope, 0);
        set_prop(scope, owner, "_ownedPorts", a.into());
        a
    });
    if let Some(mc) = as_obj(mc_val) {
        for pk in ["port1", "port2"] {
            if let Some(p) = get_prop(scope, mc, pk).filter(|v| v.boolean_value(scope)) {
                let idx = list.length();
                let _ = list.set_index(scope, idx, p);
            }
        }
    }
    rv.set(mc_val);
});

fn pick_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    surf: Local<'_, v8::Object>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Function>> {
    prop_fn(scope, surf, name).or_else(|| prop_fn(scope, global, name))
}

pub(crate) fn attach_worker_network_wrappers_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    surf: Local<'_, v8::Object>,
    wid: &str,
    owner: Option<Local<'_, v8::Object>>,
) {
    let orig_fetch = pick_fn(scope, surf, global, "fetch");
    let orig_req = pick_fn(scope, surf, global, "Request");
    let orig_xhr = pick_fn(scope, surf, global, "XMLHttpRequest");
    let orig_ws = pick_fn(scope, surf, global, "WebSocket");
    let orig_worker = pick_fn(scope, surf, global, "Worker");
    let orig_mc = pick_fn(scope, surf, global, "MessageChannel");
    let headers_ctor = pick_fn(scope, surf, global, "Headers");
    let url_ctor = pick_fn(scope, surf, global, "URL");
    let null_v: Local<v8::Value> = v8::null(scope).into();

    if let (Some(req_c), Some(url_c)) = (orig_req, url_ctor) {
        let pack = v8::Array::new(scope, 3);
        let _ = pack.set_index(scope, 0, surf.into());
        let _ = pack.set_index(scope, 1, req_c.into());
        let _ = pack.set_index(scope, 2, url_c.into());
        let wrapped = mk_ctor(scope, cb_worker_request_ctor, "Request", 1, pack.into());
        if let Some(proto) = get_prop(scope, req_c.into(), "prototype") {
            wire_wrapped_ctor_proto(scope, wrapped, proto, req_c);
            // Only rewrite `Request.prototype.constructor` in an isolated dedicated
            // worker isolate (never mutate the main Window's shared Request.prototype).
            if surf.strict_equals(global.into()) {
                if let Some(proto_o) = as_obj(proto) {
                    let ck = v8_str(scope, "constructor");
                    let _ = proto_o.define_own_property(
                        scope,
                        ck.into(),
                        wrapped.into(),
                        PropertyAttribute::DONT_ENUM,
                    );
                }
            }
        }
        let rk = v8_str(scope, "Request");
        let _ = surf.define_own_property(
            scope,
            rk.into(),
            wrapped.into(),
            PropertyAttribute::DONT_ENUM,
        );
    }
    if let Some(of) = orig_fetch {
        let pack = v8::Array::new(scope, 6);
        let wv = v8_str(scope, wid);
        let _ = pack.set_index(scope, 0, surf.into());
        let _ = pack.set_index(scope, 1, of.into());
        let _ = pack.set_index(scope, 2, orig_req.map(Into::into).unwrap_or(null_v));
        let _ = pack.set_index(scope, 3, url_ctor.map(Into::into).unwrap_or(null_v));
        let _ = pack.set_index(scope, 4, headers_ctor.map(Into::into).unwrap_or(null_v));
        let _ = pack.set_index(scope, 5, wv.into());
        let wrapped = mk_fn(scope, cb_worker_fetch, "fetch", 1, pack.into());
        if surf.strict_equals(global.into()) {
            let target_host = prop_obj(scope, surf, "WorkerGlobalScope")
                .and_then(|c| prop_obj(scope, c, "prototype"))
                .unwrap_or(surf);
            if !target_host.strict_equals(surf.into()) {
                let fk = v8_str(scope, "fetch");
                let _ = surf.delete(scope, fk.into());
            }
            set_prop(scope, target_host, "fetch", wrapped.into());
        } else {
            set_prop(scope, surf, "fetch", wrapped.into());
        }
    }
    if let Some(ox) = orig_xhr {
        install_worker_xhr(scope, global, surf, ox, url_ctor, wid);
    }
    if let Some(ow) = orig_ws {
        let pack = v8::Array::new(scope, 3);
        let _ = pack.set_index(scope, 0, surf.into());
        let _ = pack.set_index(scope, 1, ow.into());
        let _ = pack.set_index(scope, 2, url_ctor.map(Into::into).unwrap_or(null_v));
        let wrapped = mk_ctor(scope, cb_worker_ws_ctor, "WebSocket", 1, pack.into());
        if let Some(proto) = get_prop(scope, ow.into(), "prototype") {
            wire_wrapped_ctor_proto(scope, wrapped, proto, ow);
            if let Some(proto_o) = as_obj(proto) {
                let ck = v8_str(scope, "constructor");
                let _ = proto_o.define_own_property(
                    scope,
                    ck.into(),
                    wrapped.into(),
                    PropertyAttribute::DONT_ENUM,
                );
            }
        }
        for c_name in ["CONNECTING", "OPEN", "CLOSING", "CLOSED"] {
            let ck = v8_str(scope, c_name);
            if ow.has(scope, ck.into()).unwrap_or(false) {
                if let Some(cv) = get_prop(scope, ow.into(), c_name) {
                    v8::tc_scope!(let tc, scope);
                    let _ = wrapped.define_own_property(
                        tc,
                        ck.into(),
                        cv,
                        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
                    );
                    if tc.has_caught() {
                        tc.reset();
                    }
                }
            }
        }
        set_prop(scope, surf, "WebSocket", wrapped.into());
    }
    if let Some(owk) = orig_worker {
        let pack = v8::Array::new(scope, 4);
        let _ = pack.set_index(scope, 0, surf.into());
        let _ = pack.set_index(scope, 1, owk.into());
        let _ = pack.set_index(scope, 2, url_ctor.map(Into::into).unwrap_or(null_v));
        let _ = pack.set_index(scope, 3, owner.map(Into::into).unwrap_or(null_v));
        let wrapped = mk_ctor(scope, cb_worker_nested_ctor, "Worker", 2, pack.into());
        if let Some(proto) = get_prop(scope, owk.into(), "prototype") {
            wire_wrapped_ctor_proto(scope, wrapped, proto, owk);
        }
        set_prop(scope, surf, "Worker", wrapped.into());
    }
    if let (Some(omc), Some(own)) = (orig_mc, owner) {
        let pack = v8::Array::new(scope, 2);
        let _ = pack.set_index(scope, 0, omc.into());
        let _ = pack.set_index(scope, 1, own.into());
        let wrapped = mk_ctor(scope, cb_worker_mc_ctor, "MessageChannel", 0, pack.into());
        if let Some(proto) = get_prop(scope, omc.into(), "prototype") {
            wire_wrapped_ctor_proto(scope, wrapped, proto, omc);
        }
        set_prop(scope, surf, "MessageChannel", wrapped.into());
    }
}

// ---------------------------------------------------------------------------
// 7. Bare-worker realm localization for XHR / ProgressEvent / FormData
//    (ensures `TypeError` on prototype getters and `FormData` prototype chain
//    belong to the worker's own `v8::Context` realm).
// ---------------------------------------------------------------------------

fn throw_worker_type_error(
    scope: &mut v8::PinScope<'_, '_>,
    wg_opt: Option<Local<'_, v8::Object>>,
    msg: &str,
) {
    let m = v8_str(scope, msg);
    if let Some(wg) = wg_opt {
        if let Some(te_ctor) = prop_fn(scope, wg, "TypeError") {
            if let Some(err) = te_ctor.new_instance(scope, &[m.into()]) {
                scope.throw_exception(err.into());
                return;
            }
        }
    }
    let te = v8::Exception::type_error(scope, m);
    scope.throw_exception(te);
}

webidl_cb!(fn cb_bw_illegal_ctor(scope, args) {
    throw_worker_type_error(scope, as_obj(args.data()), "Illegal constructor");
});

webidl_cb!(fn cb_bw_remap_fn(scope, args, mut rv) -> Option<()> {
    let orig = crate::webidl::core::v8_util::as_fn(args.data())?;
    let argc = args.length().max(0) as usize;
    let mut fwd = Vec::with_capacity(argc);
    for i in 0..argc {
        fwd.push(args.get(i as i32));
    }
    let outcome: Result<Option<Local<v8::Value>>, Local<v8::Value>> = {
        v8::tc_scope!(let tc, scope);
        let res = orig.call(tc, args.this().into(), &fwd);
        if tc.has_caught() {
            let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            tc.reset();
            Err(ex)
        } else {
            Ok(res)
        }
    };
    match outcome {
        Ok(Some(v)) => rv.set(v),
        Ok(None) => {}
        Err(ex) => {
            let mapped = super::worker_module_v8::remap_error_to_current_realm(scope, ex);
            scope.throw_exception(mapped);
        }
    }
});

webidl_cb!(fn cb_bw_ctor_proxy(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let orig = idx_fn(scope, pack, 0)?;
    let iface = idx_str_lossy(scope, pack, 1).unwrap_or_default();
    let wg_opt = pack.get_index(scope, 2).and_then(as_obj);
    if !args.is_construct_call() {
        throw_worker_type_error(
            scope,
            wg_opt,
            &format!(
                "Failed to construct '{iface}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."
            ),
        );
        return None;
    }
    let argc = args.length().max(0) as usize;
    let mut fwd = Vec::with_capacity(argc);
    for i in 0..argc {
        fwd.push(args.get(i as i32));
    }
    let outcome: Result<Option<Local<v8::Value>>, Local<v8::Value>> = {
        v8::tc_scope!(let tc, scope);
        let res = reflect_construct(tc, global, orig, &fwd, orig.into());
        if tc.has_caught() {
            let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            tc.reset();
            Err(ex)
        } else {
            Ok(res)
        }
    };
    match outcome {
        Ok(Some(res)) => {
            if let Some(inst) = as_obj(res) {
                if let Some(local_proto) =
                    prop_obj(scope, global, &iface).and_then(|c| get_prop(scope, c, "prototype"))
                {
                    let _ = inst.set_prototype(scope, local_proto);
                }
            }
            rv.set(res);
        }
        Ok(None) => {}
        Err(ex) => {
            let mapped = super::worker_module_v8::remap_error_to_current_realm(scope, ex);
            scope.throw_exception(mapped);
        }
    }
});

fn wrap_proto_accessors_in_realm(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    dst_proto: Local<'_, v8::Object>,
    src_proto: Local<'_, v8::Object>,
) {
    let Some(obj_ctor) = prop_obj(scope, global, "Object") else {
        return;
    };
    let Some(reflect) = prop_obj(scope, global, "Reflect") else {
        return;
    };
    let Some(keys) = call_method(scope, reflect, "ownKeys", &[src_proto.into()]).and_then(as_arr)
    else {
        return;
    };
    for i in 0..keys.length() {
        let Some(k) = keys.get_index(scope, i) else {
            continue;
        };
        if k.is_string() && k.to_rust_string_lossy(scope) == "constructor" {
            continue;
        }
        let Some(desc) = call_method(
            scope,
            obj_ctor,
            "getOwnPropertyDescriptor",
            &[src_proto.into(), k],
        )
        .and_then(as_obj) else {
            continue;
        };
        let mut changed = false;
        let k_name = if k.is_string() {
            k.to_rust_string_lossy(scope)
        } else {
            String::new()
        };
        if let Some(gf) = get_prop(scope, desc, "get").and_then(crate::webidl::core::v8_util::as_fn)
        {
            let wf = mk_fn(
                scope,
                cb_bw_remap_fn,
                &format!("get {k_name}"),
                0,
                gf.into(),
            );
            set_prop(scope, desc, "get", wf.into());
            changed = true;
        }
        if let Some(sf) = get_prop(scope, desc, "set").and_then(crate::webidl::core::v8_util::as_fn)
        {
            let wf = mk_fn(
                scope,
                cb_bw_remap_fn,
                &format!("set {k_name}"),
                1,
                sf.into(),
            );
            set_prop(scope, desc, "set", wf.into());
            changed = true;
        }
        if changed || !src_proto.strict_equals(dst_proto.into()) {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(
                tc,
                obj_ctor,
                "defineProperty",
                &[dst_proto.into(), k, desc.into()],
            );
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
}

pub(crate) fn localize_bare_worker_xhr_ifaces<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wg: Local<'s, v8::Object>,
) {
    let Some(obj_ctor) = prop_obj(scope, wg, "Object") else {
        return;
    };
    let Some(obj_proto) = get_prop(scope, obj_ctor, "prototype") else {
        return;
    };
    let fn_proto = prop_obj(scope, wg, "Function").and_then(|c| get_prop(scope, c, "prototype"));

    // 1. Localize XMLHttpRequestEventTarget prototype accessors onto a worker-owned proto.
    let mut new_xhret_proto: Option<Local<v8::Object>> = None;
    let mut new_xhret_ctor: Option<Local<v8::Function>> = None;
    if let Some(orig_et_ctor) = prop_fn(scope, wg, "XMLHttpRequestEventTarget") {
        if let Some(orig_et_proto) =
            get_prop(scope, orig_et_ctor.into(), "prototype").and_then(as_obj)
        {
            let parent_proto = orig_et_proto.get_prototype(scope).unwrap_or(obj_proto);
            if let Some(local_proto) =
                call_method(scope, obj_ctor, "create", &[parent_proto]).and_then(as_obj)
            {
                wrap_proto_accessors_in_realm(scope, wg, local_proto, orig_et_proto);
                let local_ctor = mk_ctor(
                    scope,
                    cb_bw_illegal_ctor,
                    "XMLHttpRequestEventTarget",
                    0,
                    wg.into(),
                );
                let ck = v8_str(scope, "constructor");
                let _ = local_proto.define_own_property(
                    scope,
                    ck.into(),
                    local_ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                wire_wrapped_ctor_proto(scope, local_ctor, local_proto.into(), orig_et_ctor);
                set_prop(scope, wg, "XMLHttpRequestEventTarget", local_ctor.into());
                new_xhret_proto = Some(local_proto);
                new_xhret_ctor = Some(local_ctor);
            }
        }
    }

    // 1b. Localize XMLHttpRequestUpload so its ctor and prototype inherit from
    // the worker-owned XMLHttpRequestEventTarget.
    if let (Some(et_proto), Some(et_ctor)) = (new_xhret_proto, new_xhret_ctor) {
        if let Some(orig_up_ctor) = prop_fn(scope, wg, "XMLHttpRequestUpload") {
            if let Some(orig_up_proto) =
                get_prop(scope, orig_up_ctor.into(), "prototype").and_then(as_obj)
            {
                if let Some(local_proto) =
                    call_method(scope, obj_ctor, "create", &[et_proto.into()]).and_then(as_obj)
                {
                    wrap_proto_accessors_in_realm(scope, wg, local_proto, orig_up_proto);
                    let local_ctor = mk_ctor(
                        scope,
                        cb_bw_illegal_ctor,
                        "XMLHttpRequestUpload",
                        0,
                        wg.into(),
                    );
                    let ck = v8_str(scope, "constructor");
                    let _ = local_proto.define_own_property(
                        scope,
                        ck.into(),
                        local_ctor.into(),
                        PropertyAttribute::DONT_ENUM,
                    );
                    let pk = v8_str(scope, "prototype");
                    let _ = local_ctor.define_own_property(
                        scope,
                        pk.into(),
                        local_proto.into(),
                        PropertyAttribute::READ_ONLY
                            | PropertyAttribute::DONT_ENUM
                            | PropertyAttribute::DONT_DELETE,
                    );
                    let _ = local_ctor.set_prototype(scope, et_ctor.into());
                    set_prop(scope, wg, "XMLHttpRequestUpload", local_ctor.into());
                }
            }
        }
    }

    // 2. Localize XMLHttpRequest.prototype (already worker-owned via `install_worker_xhr`).
    if let Some(xhr_ctor) = prop_obj(scope, wg, "XMLHttpRequest") {
        if let Some(xhr_proto) = get_prop(scope, xhr_ctor, "prototype").and_then(as_obj) {
            if let Some(etp) = new_xhret_proto {
                let _ = xhr_proto.set_prototype(scope, etp.into());
                if let Some(et_ctor) = prop_obj(scope, wg, "XMLHttpRequestEventTarget") {
                    let _ = xhr_ctor.set_prototype(scope, et_ctor.into());
                }
            }
            wrap_proto_accessors_in_realm(scope, wg, xhr_proto, xhr_proto);
        }
    }

    // 3. Localize ProgressEvent.prototype accessors.
    if let Some(orig_pe_ctor) = prop_fn(scope, wg, "ProgressEvent") {
        if let Some(orig_pe_proto) =
            get_prop(scope, orig_pe_ctor.into(), "prototype").and_then(as_obj)
        {
            let parent_proto = orig_pe_proto.get_prototype(scope).unwrap_or(obj_proto);
            if let Some(local_proto) =
                call_method(scope, obj_ctor, "create", &[parent_proto]).and_then(as_obj)
            {
                wrap_proto_accessors_in_realm(scope, wg, local_proto, orig_pe_proto);
                let ppack = v8::Array::new(scope, 3);
                let _ = ppack.set_index(scope, 0, orig_pe_ctor.into());
                let pnm = v8_str(scope, "ProgressEvent");
                let _ = ppack.set_index(scope, 1, pnm.into());
                let _ = ppack.set_index(scope, 2, wg.into());
                let local_ctor = mk_ctor(scope, cb_bw_ctor_proxy, "ProgressEvent", 1, ppack.into());
                let ck = v8_str(scope, "constructor");
                let _ = local_proto.define_own_property(
                    scope,
                    ck.into(),
                    local_ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                wire_wrapped_ctor_proto(scope, local_ctor, local_proto.into(), orig_pe_ctor);
                set_prop(scope, wg, "ProgressEvent", local_ctor.into());
            }
        }
    }

    // 4. Localize FormData so its constructor & prototype link to worker intrinsics.
    if let Some(orig_fd_ctor) = prop_fn(scope, wg, "FormData") {
        if let Some(orig_fd_proto) =
            get_prop(scope, orig_fd_ctor.into(), "prototype").and_then(as_obj)
        {
            if let Some(local_proto) =
                call_method(scope, obj_ctor, "create", &[obj_proto]).and_then(as_obj)
            {
                wrap_proto_accessors_in_realm(scope, wg, local_proto, orig_fd_proto);
                let fpack = v8::Array::new(scope, 3);
                let _ = fpack.set_index(scope, 0, orig_fd_ctor.into());
                let fnm = v8_str(scope, "FormData");
                let _ = fpack.set_index(scope, 1, fnm.into());
                let _ = fpack.set_index(scope, 2, wg.into());
                let local_ctor = mk_ctor(scope, cb_bw_ctor_proxy, "FormData", 0, fpack.into());
                let ck = v8_str(scope, "constructor");
                let _ = local_proto.define_own_property(
                    scope,
                    ck.into(),
                    local_ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                let pk = v8_str(scope, "prototype");
                let _ = local_ctor.define_own_property(
                    scope,
                    pk.into(),
                    local_proto.into(),
                    PropertyAttribute::READ_ONLY
                        | PropertyAttribute::DONT_ENUM
                        | PropertyAttribute::DONT_DELETE,
                );
                if let Some(fp) = fn_proto {
                    let _ = local_ctor.set_prototype(scope, fp);
                }
                set_prop(scope, wg, "FormData", local_ctor.into());
            }
        }
    }
}
