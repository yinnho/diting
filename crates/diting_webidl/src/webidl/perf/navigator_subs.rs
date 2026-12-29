//! Sub-object methods and async callbacks for `navigator_persona.rs`.

use super::navigator_persona::mk_fn;
use crate::webidl::core::convert::{new_dom_exception, throw_type_error};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_fn, idx_str_lossy, priv_call, prop_bool, prop_fn, prop_i32,
    prop_obj, prop_str_lossy, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::Local;

pub(crate) use crate::webidl::core::v8_util::promise_resolve;

pub(crate) use crate::webidl::core::v8_util::promise_reject;

pub(crate) fn new_type_error<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    msg: &str,
) -> Local<'s, v8::Value> {
    let m = v8_str(scope, msg);
    v8::Exception::type_error(scope, m)
}

pub(crate) fn fp_rand(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    seed: i32,
) -> f64 {
    let sv = v8::Integer::new(scope, seed);
    call_global(scope, global, "_fpRand", &[sv.into()])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.5)
}

pub(crate) fn dir_scope(url: &str) -> String {
    match url.rfind('/') {
        Some(i) => url[..=i].to_string(),
        None => url.to_string(),
    }
}

pub(crate) fn is_js_mime(ct: &str) -> bool {
    diting_runtime::modules::is_javascript_mime_essence(ct)
}

#[cfg(test)]
mod tests {
    use super::is_js_mime;

    #[test]
    fn wave_h_is_js_mime_covers_all_16_whatwg_js_essences() {
        for mime in [
            "application/ecmascript",
            "application/javascript",
            "application/x-ecmascript",
            "application/x-javascript",
            "text/ecmascript",
            "text/javascript",
            "text/javascript1.0",
            "text/javascript1.1",
            "text/javascript1.2",
            "text/javascript1.3",
            "text/javascript1.4",
            "text/javascript1.5",
            "text/jscript",
            "text/livescript",
            "text/x-ecmascript",
            "text/x-javascript",
            "Text/JavaScript1.5; charset=utf-8",
        ] {
            assert!(is_js_mime(mime), "must accept WHATWG JS MIME {mime}");
        }
        assert!(!is_js_mime("text/plain"));
        assert!(!is_js_mime("application/json"));
    }
}

pub(crate) fn make_sw_registration<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    scope_url: &str,
) -> Local<'s, v8::Object> {
    let obj = v8::Object::new(scope);
    let sv = v8_str(scope, scope_url);
    let imp = v8_str(scope, "imports");
    let null_v = v8::null(scope);
    set_prop(scope, obj, "scope", sv.into());
    set_prop(scope, obj, "updateViaCache", imp.into());
    set_prop(scope, obj, "active", null_v.into());
    set_prop(scope, obj, "installing", null_v.into());
    set_prop(scope, obj, "waiting", null_v.into());
    let f_upd = mk_fn(scope, cb_sub_method, "update", 0, 1);
    let f_unr = mk_fn(scope, cb_sub_method, "unregister", 0, 2);
    let f_add = mk_fn(scope, cb_sub_method, "addEventListener", 0, 0);
    let f_rem = mk_fn(scope, cb_sub_method, "removeEventListener", 0, 0);
    let f_dis = mk_fn(scope, cb_sub_method, "dispatchEvent", 0, 3);
    set_prop(scope, obj, "update", f_upd.into());
    set_prop(scope, obj, "unregister", f_unr.into());
    set_prop(scope, obj, "addEventListener", f_add.into());
    set_prop(scope, obj, "removeEventListener", f_rem.into());
    set_prop(scope, obj, "dispatchEvent", f_dis.into());
    let global = scope.get_current_context().global(scope);
    crate::webidl::worker::service_worker_fetch::attach_sw_reg_managers(scope, global, obj);
    obj
}

webidl_cb!(pub(crate) fn cb_sub_method(scope, args, mut rv) {
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);

    match kind {
        0 => {}
        1 => {
            let u = v8::undefined(scope);
            rv_opt(&mut rv, promise_resolve(scope, global, u.into()));
        }
        2 => {
            let t = v8::Boolean::new(scope, true);
            rv_opt(&mut rv, promise_resolve(scope, global, t.into()));
        }
        3 => rv.set_bool(false),
        4 => {
            let f = v8::Boolean::new(scope, false);
            rv_opt(&mut rv, promise_resolve(scope, global, f.into()));
        }
        5 => {
            let n = v8::null(scope);
            rv_opt(&mut rv, promise_resolve(scope, global, n.into()));
        }
        6 => {
            let s = v8_str(scope, "");
            rv_opt(&mut rv, promise_resolve(scope, global, s.into()));
        }
        7 => {
            let o = v8::Object::new(scope);
            rv_opt(&mut rv, promise_resolve(scope, global, o.into()));
        }
        8 => {
            let a = v8::Array::new(scope, 0);
            rv_opt(&mut rv, promise_resolve(scope, global, a.into()));
        }
        9 => {
            let err = new_dom_exception(scope, "Permission denied.", "NotAllowedError");
            rv_opt(&mut rv, promise_reject(scope, global, err));
        }
        10 => {
            let err = new_dom_exception(scope, "NotAllowedError", "Error");
            rv_opt(&mut rv, promise_reject(scope, global, err));
        }
        11 => {
            if let Some(geo) =
                crate::webidl::core::v8_util::priv_get_arr(scope, global, b"diting#g:geo_override")
            {
                let lat = geo
                    .get_index(scope, 0)
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let lon = geo
                    .get_index(scope, 1)
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let acc = geo
                    .get_index(scope, 2)
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(20.0);
                let a0 = v8::Number::new(scope, lat).into();
                let a1 = v8::Number::new(scope, lon).into();
                let a2 = v8::Number::new(scope, acc).into();
                let pos = priv_call(
                    scope,
                    global,
                    b"diting#g:makeGeolocationPosition",
                    &[a0, a1, a2],
                )
                .unwrap_or_else(|| v8::undefined(scope).into());
                if let Some(cb) = as_fn(args.get(0)) {
                    let _ = cb.call(scope, global.into(), &[pos]);
                }
            } else if let Some(err_cb) = as_fn(args.get(1)) {
                let err_obj = v8::Object::new(scope);
                let c1 = v8::Integer::new(scope, 1).into();
                let c2 = v8::Integer::new(scope, 2).into();
                let c3 = v8::Integer::new(scope, 3).into();
                let msg = v8_str(scope, "User denied Geolocation").into();
                set_prop(scope, err_obj, "code", c1);
                set_prop(scope, err_obj, "message", msg);
                set_prop(scope, err_obj, "PERMISSION_DENIED", c1);
                set_prop(scope, err_obj, "POSITION_UNAVAILABLE", c2);
                set_prop(scope, err_obj, "TIMEOUT", c3);
                let _ = err_cb.call(scope, global.into(), &[err_obj.into()]);
            }
        }
        12 => {
            if let Some(geo) =
                crate::webidl::core::v8_util::priv_get_arr(scope, global, b"diting#g:geo_override")
            {
                if let Some(cb) = as_fn(args.get(0)) {
                    let lat = geo
                        .get_index(scope, 0)
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    let lon = geo
                        .get_index(scope, 1)
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    let acc = geo
                        .get_index(scope, 2)
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(20.0);
                    let a0 = v8::Number::new(scope, lat).into();
                    let a1 = v8::Number::new(scope, lon).into();
                    let a2 = v8::Number::new(scope, acc).into();
                    let pos = priv_call(
                        scope,
                        global,
                        b"diting#g:makeGeolocationPosition",
                        &[a0, a1, a2],
                    )
                    .unwrap_or_else(|| v8::undefined(scope).into());
                    let _ = cb.call(scope, global.into(), &[pos]);
                }
                rv.set_int32(1);
            } else {
                if let Some(err_cb) = as_fn(args.get(1)) {
                    let err_obj = v8::Object::new(scope);
                    let c1 = v8::Integer::new(scope, 1).into();
                    let c2 = v8::Integer::new(scope, 2).into();
                    let c3 = v8::Integer::new(scope, 3).into();
                    let msg = v8_str(scope, "User denied Geolocation").into();
                    set_prop(scope, err_obj, "code", c1);
                    set_prop(scope, err_obj, "message", msg);
                    set_prop(scope, err_obj, "PERMISSION_DENIED", c1);
                    set_prop(scope, err_obj, "POSITION_UNAVAILABLE", c2);
                    set_prop(scope, err_obj, "TIMEOUT", c3);
                    let _ = err_cb.call(scope, global.into(), &[err_obj.into()]);
                }
                rv.set_int32(0);
            }
        }
        13 => {
            if let Some(cb) = as_fn(args.get(0)) {
                let a0 = v8::Number::new(scope, 0.0).into();
                let a1 = v8::Number::new(scope, 5_000_000_000.0).into();
                let _ = cb.call(scope, global.into(), &[a0, a1]);
            }
        }
        14 => {
            let devs = [
                ("default", "audioinput", "", "default"),
                ("comms", "audioinput", "", "comms"),
                ("default", "audiooutput", "", "default"),
                ("", "videoinput", "", ""),
            ];
            let arr = v8::Array::new(scope, devs.len() as i32);
            for (i, (id, kind_s, label, gid)) in devs.iter().enumerate() {
                let o = v8::Object::new(scope);
                let v0 = v8_str(scope, id);
                let v1 = v8_str(scope, kind_s);
                let v2 = v8_str(scope, label);
                let v3 = v8_str(scope, gid);
                set_prop(scope, o, "deviceId", v0.into());
                set_prop(scope, o, "kind", v1.into());
                set_prop(scope, o, "label", v2.into());
                set_prop(scope, o, "groupId", v3.into());
                arr.set_index(scope, i as u32, o.into());
            }
            rv_opt(&mut rv, promise_resolve(scope, global, arr.into()));
        }
        15 => {
            let loc = prop_obj(scope, global, "location");
            let loc_href = loc
                .and_then(|l| get_prop(scope, l, "href"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let loc_origin = loc
                .and_then(|l| get_prop(scope, l, "origin"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            rv_opt(
                &mut rv,
                sw_register_with_base(
                    scope,
                    global,
                    &loc_href,
                    &loc_origin,
                    args.get(0),
                    args.get(1),
                ),
            );
        }
        16 => {
            lock_manager_request(scope, global, &args, &mut rv);
        }
        17 => {
            lock_manager_query(scope, global, &mut rv);
        }
        18 => {
            let usage = (fp_rand(scope, global, 640) * 100_000_000.0).floor();
            let o = v8::Object::new(scope);
            let qv = v8::Number::new(scope, 5_000_000_000.0);
            let uv = v8::Number::new(scope, usage);
            set_prop(scope, o, "quota", qv.into());
            set_prop(scope, o, "usage", uv.into());
            rv_opt(&mut rv, promise_resolve(scope, global, o.into()));
        }
        19 => rv.set(v8_str(scope, "bgra8unorm").into()),
        20 => {
            let o = v8::Object::new(scope);
            let t = v8::Boolean::new(scope, true);
            set_prop(scope, o, "supported", t.into());
            set_prop(scope, o, "smooth", t.into());
            set_prop(scope, o, "powerEfficient", t.into());
            rv_opt(&mut rv, promise_resolve(scope, global, o.into()));
        }
        21 => {
            let name = as_obj(args.get(0))
                .and_then(|o| get_prop(scope, o, "name"))
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let state = match name.as_str() {
                "geolocation"
                    if crate::webidl::core::v8_util::priv_get_arr(
                        scope,
                        global,
                        b"diting#g:geo_override",
                    )
                    .is_some() =>
                {
                    "granted"
                }
                "clipboard-write"
                | "background-sync"
                | "periodic-background-sync"
                | "accelerometer"
                | "gyroscope"
                | "magnetometer"
                | "ambient-light-sensor"
                | "payment-handler"
                | "accessibility-events"
                | "screen-wake-lock"
                | "background-fetch" => "granted",
                _ => "prompt",
            };
            let proto = prop_obj(scope, global, "PermissionStatus")
                .and_then(|c| get_prop(scope, c, "prototype"))
                .or_else(|| {
                    prop_obj(scope, global, "EventTarget")
                        .and_then(|c| get_prop(scope, c, "prototype"))
                })
                .unwrap_or_else(|| v8::null(scope).into());
            let status = v8::Object::with_prototype_and_properties(scope, proto, &[], &[]);
            let nk = v8_str(scope, "name");
            let nv = v8_str(scope, &name);
            let mut d1 = v8::PropertyDescriptor::new_from_value_writable(nv.into(), false);
            d1.set_enumerable(true);
            d1.set_configurable(true);
            let _ = status.define_property(scope, nk.into(), &d1);
            let sk = v8_str(scope, "state");
            let sv = v8_str(scope, state);
            let mut d2 = v8::PropertyDescriptor::new_from_value_writable(sv.into(), false);
            d2.set_enumerable(true);
            d2.set_configurable(true);
            let _ = status.define_property(scope, sk.into(), &d2);
            let ok_k = v8_str(scope, "onchange");
            let null_v = v8::null(scope);
            let mut d3 = v8::PropertyDescriptor::new_from_value_writable(null_v.into(), true);
            d3.set_enumerable(true);
            d3.set_configurable(true);
            let _ = status.define_property(scope, ok_k.into(), &d3);
            rv_opt(&mut rv, promise_resolve(scope, global, status.into()));
        }
        22 => {
            rv_opt(&mut rv, crate::webidl::worker::service_worker::sw_get_registration(scope, global, args.get(0)));
        }
        23 => {
            rv_opt(&mut rv, crate::webidl::worker::service_worker::sw_get_registrations(scope, global));
        }
        _ => {}
    }
});

pub(crate) fn sw_register_with_base<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    base_href: &str,
    base_origin: &str,
    script_arg: Local<'_, v8::Value>,
    opts_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let su_res = {
        v8::tc_scope!(let tc, scope);
        let lh = v8_str(tc, base_href);
        prop_fn(tc, global, "URL")
            .and_then(|u| u.new_instance(tc, &[script_arg, lh.into()]))
            .map(|u| {
                let href = prop_str_lossy(tc, u, "href").unwrap_or_default();
                let origin = prop_str_lossy(tc, u, "origin").unwrap_or_default();
                (href, origin)
            })
    };
    let Some((su_href, su_origin)) = su_res else {
        let err = new_type_error(
            scope,
            "Failed to register a ServiceWorker: The URL is not valid.",
        );
        return promise_reject(scope, global, err);
    };
    let mut scope_str = dir_scope(&su_href);
    let mut is_module = false;
    if let Some(opts) = as_obj(opts_arg) {
        if let Some(ty_v) = get_prop(scope, opts, "type").filter(|v| !v.is_undefined()) {
            let ty_s = ty_v
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            match ty_s.as_str() {
                "classic" => is_module = false,
                "module" => is_module = true,
                other => {
                    let err = new_type_error(
                        scope,
                        &format!(
                            "Failed to register a ServiceWorker: The provided value '{other}' is not a valid enum value of type WorkerType."
                        ),
                    );
                    return promise_reject(scope, global, err);
                }
            }
        }
        if let Some(sc_v) = get_prop(scope, opts, "scope")
            && sc_v.boolean_value(scope)
        {
            let parsed = {
                v8::tc_scope!(let tc, scope);
                let lh = v8_str(tc, base_href);
                prop_fn(tc, global, "URL")
                    .and_then(|u| u.new_instance(tc, &[sc_v, lh.into()]))
                    .and_then(|u| get_prop(tc, u, "href"))
                    .map(|v| v.to_rust_string_lossy(tc))
            };
            scope_str = parsed.unwrap_or_else(|| dir_scope(base_href));
        }
    }
    if su_origin != base_origin {
        let err = new_dom_exception(
            scope,
            &format!(
                "Failed to register a ServiceWorker: The origin of the provided scriptURL ('{su_origin}') does not match the current origin ('{base_origin}')."
            ),
            "SecurityError",
        );
        return promise_reject(scope, global, err);
    }
    let ctx = v8::Array::new(scope, 3);
    let sc_v = v8_str(scope, &scope_str);
    let hu_v = v8_str(scope, &su_href);
    let mod_v = v8::Boolean::new(scope, is_module);
    ctx.set_index(scope, 0, sc_v.into());
    ctx.set_index(scope, 1, hu_v.into());
    ctx.set_index(scope, 2, mod_v.into());
    crate::webidl::worker::service_worker::note_inflight_register(scope, global, &scope_str);
    let sw_init = v8::Object::new(scope);
    crate::webidl::core::v8_util::set_priv_bool(
        scope,
        sw_init,
        crate::webidl::core::v8_util::PRIV_FETCH_SKIP_DOC_CSP,
        true,
    );
    crate::webidl::worker::service_worker::enter_internal_sw_fetch(scope, global);
    let fp = call_global(scope, global, "fetch", &[hu_v.into(), sw_init.into()]).or_else(|| {
        call_global(
            scope,
            global,
            "__ditingFetchShim",
            &[hu_v.into(), sw_init.into()],
        )
    });
    crate::webidl::worker::service_worker::exit_internal_sw_fetch(scope, global);
    if let Some(fp) = fp
        && let Some(po) = as_obj(fp)
        && let Some(then_f) = prop_fn(scope, po, "then")
        && let (Some(on_ok), Some(on_err)) = (
            make_native_fn(scope, cb_sw_reg_then, "", 1, Some(ctx.into())),
            make_native_fn(scope, cb_sw_reg_catch, "", 1, Some(ctx.into())),
        )
        && let Some(res) = then_f.call(scope, po.into(), &[on_ok.into(), on_err.into()])
    {
        return Some(res);
    }
    crate::webidl::worker::service_worker::clear_inflight_register(scope, global, &scope_str);
    None
}

webidl_cb!(pub(crate) fn cb_sw_reg_then(scope, global, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let scope_str = idx_str_lossy(scope, ctx, 0).unwrap_or_default();
    let su_href = idx_str_lossy(scope, ctx, 1).unwrap_or_default();
    let r = as_obj(args.get(0))?;
    let ok = prop_bool(scope, r, "ok");
    if !ok {
        crate::webidl::worker::service_worker::clear_inflight_register(scope, global, &scope_str);
        let status = prop_i32(scope, r, "status").unwrap_or(0);
        throw_type_error(
            scope,
            &format!(
                "Failed to register a ServiceWorker for scope ('{scope_str}') with script ('{su_href}'): A bad HTTP response code ({status}) was received when fetching the script."
            ),
        );
        return None;
    }
    let ct = prop_obj(scope, r, "headers")
        .and_then(|h| {
            let gf = prop_fn(scope, h, "get")?;
            let k = v8_str(scope, "content-type");
            gf.call(scope, h.into(), &[k.into()])
        })
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let ct_base = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !is_js_mime(&ct_base) {
        crate::webidl::worker::service_worker::clear_inflight_register(scope, global, &scope_str);
        let err = new_dom_exception(
            scope,
            &format!(
                "Failed to register a ServiceWorker for scope ('{scope_str}') with script ('{su_href}'): The script has an unsupported MIME type ('{ct_base}')."
            ),
            "SecurityError",
        );
        scope.throw_exception(err);
        return None;
    }
    rv_opt(&mut rv, crate::webidl::worker::service_worker_fetch::complete_sw_register_from_response(
        scope, global, ctx, &scope_str, &su_href, r,
    ));
});

webidl_cb!(pub(crate) fn cb_sw_reg_catch(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let scope_str = idx_str_lossy(scope, ctx, 0).unwrap_or_default();
    let su_href = idx_str_lossy(scope, ctx, 1).unwrap_or_default();
    crate::webidl::worker::service_worker::clear_inflight_register(scope, global, &scope_str);
    throw_type_error(
        scope,
        &format!(
            "Failed to register a ServiceWorker for scope ('{scope_str}') with script ('{su_href}'): Registration failed - the worker script fetch failed."
        ),
    );
});

const LOCK_OP_RUN: i32 = 0;
const LOCK_OP_RELEASE_OK: i32 = 1;
const LOCK_OP_RELEASE_ERR: i32 = 2;
const LOCK_OP_ABORT: i32 = 3;

static NEXT_LOCK_WIN_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) fn install_iframe_navigator_with_locks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iframe_win: Local<'_, v8::Object>,
) {
    let Some(top_nav) = prop_obj(scope, global, "navigator") else {
        return;
    };
    let Some(obj_ctor) = prop_obj(scope, global, "Object") else {
        set_prop(scope, iframe_win, "navigator", top_nav.into());
        return;
    };
    let Some(inav) =
        crate::webidl::fetch::blob_form::call_method(scope, obj_ctor, "create", &[top_nav.into()])
            .and_then(as_obj)
    else {
        set_prop(scope, iframe_win, "navigator", top_nav.into());
        return;
    };
    let tv = v8::Boolean::new(scope, true);
    crate::webidl::core::v8_util::priv_set(scope, inav, b"diting:is_iframe_nav", tv.into());
    if let Some(top_locks) = prop_obj(scope, top_nav, "locks")
        && let Some(ilocks) = crate::webidl::fetch::blob_form::call_method(
            scope,
            obj_ctor,
            "create",
            &[top_locks.into()],
        )
        .and_then(as_obj)
    {
        crate::webidl::core::v8_util::priv_set(
            scope,
            ilocks,
            crate::webidl::iframe::iframe_win_native::PRIV_FN_REALM_WIN,
            iframe_win.into(),
        );
        let lk = v8_str(scope, "locks");
        let _ =
            inav.define_own_property(scope, lk.into(), ilocks.into(), v8::PropertyAttribute::NONE);
    }
    set_prop(scope, iframe_win, "navigator", inav.into());
}

pub(crate) fn lock_client_id_for_context(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> String {
    lock_client_id_for_context_with_this(scope, global, None)
}

fn lock_client_id_for_context_with_this(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_obj: Option<Local<'_, v8::Object>>,
) -> String {
    let base = crate::worker_bridge::with_realm_bridge(scope, |b| b.client_id.clone())
        .unwrap_or_else(|| "realm-local".to_string());
    let win_opt = this_obj
        .and_then(|t| {
            crate::webidl::core::v8_util::priv_get_obj(
                scope,
                t,
                crate::webidl::iframe::iframe_win_native::PRIV_FN_REALM_WIN,
            )
        })
        .or_else(|| crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global))
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global))
        .filter(|w| !w.strict_equals(global.into()));
    let Some(win) = win_opt else {
        return base;
    };
    let pk = v8::String::new_from_one_byte(
        scope,
        b"diting:lock_win_id",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let priv_k = v8::Private::for_api(scope, Some(pk));
    let wid = if win.has_private(scope, priv_k) == Some(true) {
        win.get_private(scope, priv_k)
            .and_then(|v| v.number_value(scope))
            .map(|n| n as u64)
            .unwrap_or(0)
    } else {
        let id = NEXT_LOCK_WIN_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id_v = v8::Number::new(scope, id as f64);
        let _ = win.set_private(scope, priv_k, id_v.into());
        id
    };
    if wid > 0 {
        format!("{base}:win:{wid}")
    } else {
        base
    }
}

pub(crate) fn release_locks_for_window(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    let pk = v8::String::new_from_one_byte(
        scope,
        b"diting:lock_win_id",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let priv_k = v8::Private::for_api(scope, Some(pk));
    if win.has_private(scope, priv_k) != Some(true) {
        return;
    }
    let Some(wid) = win
        .get_private(scope, priv_k)
        .and_then(|v| v.number_value(scope))
        .map(|n| n as u64)
        .filter(|&n| n > 0)
    else {
        return;
    };
    let _ = crate::worker_bridge::with_realm_bridge(scope, |b| {
        let cid = format!("{}:win:{wid}", b.client_id);
        b.origin_ctx.locks.release_all_for_client(&cid);
        b.origin_ctx.shared_workers.disconnect_owner(&cid);
    });
}

fn pending_locks_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Map> {
    if let Some(m) =
        crate::webidl::core::v8_util::priv_get_map(scope, global, b"diting#g:pendingLocks")
    {
        return m;
    }
    let m = v8::Map::new(scope);
    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:pendingLocks", m.into());
    m
}

fn make_lock_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
    mode: &str,
) -> Local<'s, v8::Object> {
    let lock = v8::Object::new(scope);
    let nv = v8_str(scope, name);
    let mv = v8_str(scope, mode);
    set_prop(scope, lock, "name", nv.into());
    set_prop(scope, lock, "mode", mv.into());
    lock
}

fn new_promise_with_resolvers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(
    Local<'s, v8::Value>,
    Local<'s, v8::Function>,
    Local<'s, v8::Function>,
)> {
    let p_ctor = prop_obj(scope, global, "Promise")?;
    let wr = crate::webidl::fetch::blob_form::call_method(scope, p_ctor, "withResolvers", &[])
        .and_then(as_obj)?;
    let promise = get_prop(scope, wr, "promise")?;
    let res_fn = prop_fn(scope, wr, "resolve")?;
    let rej_fn = prop_fn(scope, wr, "reject")?;
    Some((promise, res_fn, rej_fn))
}

fn make_lock_rel_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    op: i32,
    settle_fn: Local<'_, v8::Function>,
    part_key: &str,
    lock_id: u64,
) -> Option<Local<'s, v8::Function>> {
    let arr = v8::Array::new(scope, 4);
    let ov = v8::Integer::new(scope, op);
    let pkv = v8_str(scope, part_key);
    let idv = v8::Number::new(scope, lock_id as f64);
    arr.set_index(scope, 0, ov.into());
    arr.set_index(scope, 1, settle_fn.into());
    arr.set_index(scope, 2, pkv.into());
    arr.set_index(scope, 3, idv.into());
    make_native_fn(scope, cb_locks_then, "", 1, Some(arr.into()))
}

#[allow(clippy::too_many_arguments)] // Web Locks callback scheduler carrying V8 scope, lock metadata, and promise resolver
fn schedule_lock_run(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Value>,
    lock_v: Local<'_, v8::Value>,
    res_fn: Local<'_, v8::Function>,
    rej_fn: Local<'_, v8::Function>,
    part_key: &str,
    lock_id: u64,
) {
    let pack = v8::Array::new(scope, 7);
    let op_v = v8::Integer::new(scope, LOCK_OP_RUN);
    let pk_v = v8_str(scope, part_key);
    let id_v = v8::Number::new(scope, lock_id as f64);
    pack.set_index(scope, 0, op_v.into());
    pack.set_index(scope, 1, cb);
    pack.set_index(scope, 2, lock_v);
    pack.set_index(scope, 3, res_fn.into());
    pack.set_index(scope, 4, rej_fn.into());
    pack.set_index(scope, 5, pk_v.into());
    pack.set_index(scope, 6, id_v.into());
    let u = v8::undefined(scope);
    if let Some(p) = promise_resolve(scope, global, u.into()).and_then(as_obj)
        && let Some(tf) = prop_fn(scope, p, "then")
        && let Some(f) = make_native_fn(scope, cb_locks_then, "", 0, Some(pack.into()))
    {
        let _ = tf.call(scope, p.into(), &[f.into()]);
    }
}

#[allow(clippy::too_many_arguments)] // Web Locks callback invocation/release handler carrying lock and promise handles
fn invoke_lock_cb_and_release(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
    lock_v: Local<'_, v8::Value>,
    res_fn: Local<'_, v8::Function>,
    rej_fn: Local<'_, v8::Function>,
    part_key: &str,
    lock_id: u64,
) {
    let release_now = |sc: &mut v8::PinScope<'_, '_>| {
        if lock_id > 0 {
            let _ = crate::worker_bridge::with_realm_bridge(sc, |b| {
                b.origin_ctx.locks.release(part_key, lock_id);
            });
        }
    };
    let res_opt = {
        v8::tc_scope!(let tc, scope);
        let ret = cb.call(tc, global.into(), &[lock_v]);
        if tc.has_caught() {
            if tc.has_terminated() || tc.is_execution_terminating() {
                let _ = tc.rethrow();
                release_now(tc);
                return;
            }
            let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            diting_runtime::tc_reset_safe!(tc);
            release_now(tc);
            let _ = rej_fn.call(tc, global.into(), &[ex]);
            return;
        }
        ret
    };
    let ret_val = res_opt.unwrap_or_else(|| v8::undefined(scope).into());
    let Some(p) = promise_resolve(scope, global, ret_val).and_then(as_obj) else {
        release_now(scope);
        let _ = res_fn.call(scope, global.into(), &[ret_val]);
        return;
    };
    let Some(tf) = prop_fn(scope, p, "then") else {
        release_now(scope);
        let _ = res_fn.call(scope, global.into(), &[ret_val]);
        return;
    };
    if let (Some(on_ok), Some(on_err)) = (
        make_lock_rel_fn(scope, LOCK_OP_RELEASE_OK, res_fn, part_key, lock_id),
        make_lock_rel_fn(scope, LOCK_OP_RELEASE_ERR, rej_fn, part_key, lock_id),
    ) {
        let _ = tf.call(scope, p.into(), &[on_ok.into(), on_err.into()]);
    } else {
        release_now(scope);
        let _ = res_fn.call(scope, global.into(), &[ret_val]);
    }
}

pub(crate) fn poll_realm_lock_grants(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> usize {
    let grants = crate::worker_bridge::with_realm_bridge(scope, |b| b.lock_ep.drain_grants())
        .unwrap_or_default();
    if grants.is_empty() {
        return 0;
    }
    let count = grants.len();
    let map = pending_locks_map(scope, global);
    for g in grants {
        let key_v = v8::Number::new(scope, g.req_id as f64);
        let entry = map.get(scope, key_v.into()).and_then(as_arr);
        let _ = map.delete(scope, key_v.into());
        let Some(arr) = entry else {
            let _ = crate::worker_bridge::with_realm_bridge(scope, |b| {
                b.origin_ctx.locks.release(&g.part_key, g.lock_id);
            });
            continue;
        };
        let (Some(cb), Some(res_fn), Some(rej_fn)) = (
            idx_fn(scope, arr, 0),
            idx_fn(scope, arr, 1),
            idx_fn(scope, arr, 2),
        ) else {
            let _ = crate::worker_bridge::with_realm_bridge(scope, |b| {
                b.origin_ctx.locks.release(&g.part_key, g.lock_id);
            });
            continue;
        };
        let lock_obj = make_lock_obj(scope, &g.name, g.mode.as_str());
        invoke_lock_cb_and_release(
            scope,
            global,
            cb,
            lock_obj.into(),
            res_fn,
            rej_fn,
            &g.part_key,
            g.lock_id,
        );
    }
    count
}

fn lock_manager_request<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    args: &v8::FunctionCallbackArguments<'s>,
    rv: &mut v8::ReturnValue<'s, v8::Value>,
) {
    let reject_with = |sc: &mut v8::PinScope<'s, '_>,
                       rv_out: &mut v8::ReturnValue<'s, v8::Value>,
                       err: Local<'s, v8::Value>| {
        rv_opt(rv_out, promise_reject(sc, global, err));
    };
    if args.length() < 2 {
        let err = new_type_error(
            scope,
            "Failed to execute 'request' on 'LockManager': 2 arguments required.",
        );
        reject_with(scope, rv, err);
        return;
    }
    let Some(name_js) = args.get(0).to_string(scope) else {
        return;
    };
    let name_raw = name_js.to_rust_string_lossy(scope);
    let a1 = args.get(1);
    let (cb_v, opts_opt) = if a1.is_function() {
        (a1, None)
    } else {
        (args.get(2), as_obj(a1))
    };
    if !cb_v.is_function() {
        let err = new_type_error(
            scope,
            "Failed to execute 'request' on 'LockManager': parameter is not of type 'LockGrantedCallback'.",
        );
        reject_with(scope, rv, err);
        return;
    }
    let mut mode = crate::lock_manager::LockMode::Exclusive;
    let mut if_available = false;
    let mut steal = false;
    let mut signal_opt: Option<Local<v8::Object>> = None;
    if let Some(opts) = opts_opt {
        if let Some(mv) = get_prop(scope, opts, "mode").filter(|v| !v.is_undefined()) {
            let ms = mv.to_rust_string_lossy(scope);
            let Some(parsed) = crate::lock_manager::LockMode::parse(&ms) else {
                let err = new_type_error(
                    scope,
                    &format!(
                        "Failed to execute 'request' on 'LockManager': The provided value '{ms}' is not a valid enum value of type LockMode."
                    ),
                );
                reject_with(scope, rv, err);
                return;
            };
            mode = parsed;
        }
        if_available = prop_bool(scope, opts, "ifAvailable");
        steal = prop_bool(scope, opts, "steal");
        signal_opt = prop_obj(scope, opts, "signal");
    }
    if name_raw.starts_with('-')
        || (steal && if_available)
        || (steal && mode != crate::lock_manager::LockMode::Exclusive)
        || (signal_opt.is_some() && (steal || if_available))
    {
        let err = new_dom_exception(
            scope,
            "Failed to execute 'request' on 'LockManager': invalid lock request options.",
            "NotSupportedError",
        );
        reject_with(scope, rv, err);
        return;
    }
    if let Some(sig) = signal_opt
        && prop_bool(scope, sig, "aborted")
    {
        let reason = get_prop(scope, sig, "reason").unwrap_or_else(|| {
            new_dom_exception(scope, "The lock request is aborted.", "AbortError")
        });
        reject_with(scope, rv, reason);
        return;
    }
    let Some((promise, res_fn, rej_fn)) = new_promise_with_resolvers(scope, global) else {
        return;
    };
    let (_, part_key) = crate::webidl::worker::worker_core::context_partition_key(scope, global);
    let client_id = lock_client_id_for_context_with_this(scope, global, Some(args.this()));
    let decision = crate::worker_bridge::with_realm_bridge(scope, |b| {
        b.origin_ctx.locks.request(
            &part_key,
            &client_id,
            &name_raw,
            mode,
            if_available,
            steal,
            b.lock_ep.clone(),
        )
    });
    match decision {
        Some(crate::lock_manager::LockRequestDecision::Granted(lock_id)) => {
            let lock = make_lock_obj(scope, &name_raw, mode.as_str());
            schedule_lock_run(
                scope,
                global,
                cb_v,
                lock.into(),
                res_fn,
                rej_fn,
                &part_key,
                lock_id,
            );
        }
        Some(crate::lock_manager::LockRequestDecision::NotAvailable) => {
            let nl: Local<v8::Value> = v8::null(scope).into();
            schedule_lock_run(scope, global, cb_v, nl, res_fn, rej_fn, "", 0);
        }
        Some(crate::lock_manager::LockRequestDecision::Queued(req_id)) => {
            let map = pending_locks_map(scope, global);
            let entry = v8::Array::new(scope, 3);
            entry.set_index(scope, 0, cb_v);
            entry.set_index(scope, 1, res_fn.into());
            entry.set_index(scope, 2, rej_fn.into());
            let key_v = v8::Number::new(scope, req_id as f64);
            let _ = map.set(scope, key_v.into(), entry.into());
            if let Some(sig) = signal_opt {
                let pack = v8::Array::new(scope, 4);
                let op_v = v8::Integer::new(scope, LOCK_OP_ABORT);
                let pk_v = v8_str(scope, &part_key);
                pack.set_index(scope, 0, op_v.into());
                pack.set_index(scope, 1, key_v.into());
                pack.set_index(scope, 2, pk_v.into());
                pack.set_index(scope, 3, sig.into());
                if let Some(on_abort) =
                    make_native_fn(scope, cb_locks_then, "", 0, Some(pack.into()))
                {
                    let ev_k = v8_str(scope, "abort");
                    let _ = crate::webidl::fetch::blob_form::call_method(
                        scope,
                        sig,
                        "addEventListener",
                        &[ev_k.into(), on_abort.into()],
                    );
                }
            }
        }
        None => {
            let lock = make_lock_obj(scope, &name_raw, mode.as_str());
            schedule_lock_run(scope, global, cb_v, lock.into(), res_fn, rej_fn, "", 0);
        }
    }
    rv.set(promise);
}

fn lock_manager_query<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    rv: &mut v8::ReturnValue<'s, v8::Value>,
) {
    let (_, part_key) = crate::webidl::worker::worker_core::context_partition_key(scope, global);
    let (held, pending) =
        crate::worker_bridge::with_realm_bridge(scope, |b| b.origin_ctx.locks.query(&part_key))
            .unwrap_or_default();
    let to_arr = |sc: &mut v8::PinScope<'s, '_>,
                  items: Vec<crate::lock_manager::LockInfoSnapshot>| {
        let arr = v8::Array::new(sc, items.len() as i32);
        for (i, item) in items.into_iter().enumerate() {
            let o = v8::Object::new(sc);
            let nv = v8_str(sc, &item.name);
            let mv = v8_str(sc, item.mode.as_str());
            let cv = v8_str(sc, &item.client_id);
            set_prop(sc, o, "name", nv.into());
            set_prop(sc, o, "mode", mv.into());
            set_prop(sc, o, "clientId", cv.into());
            arr.set_index(sc, i as u32, o.into());
        }
        arr
    };
    let o = v8::Object::new(scope);
    let h = to_arr(scope, held);
    let p = to_arr(scope, pending);
    set_prop(scope, o, "held", h.into());
    set_prop(scope, o, "pending", p.into());
    rv_opt(rv, promise_resolve(scope, global, o.into()));
}

webidl_cb!(pub(crate) fn cb_locks_then(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let first = pack.get_index(scope, 0)?;
    if !first.is_int32() {
        let cb = idx_fn(scope, pack, 0)?;
        let lock = pack
            .get_index(scope, 1)
            .unwrap_or_else(|| v8::undefined(scope).into());
        rv_opt(&mut rv, cb.call(scope, global.into(), &[lock]));
        return None;
    }
    match first.int32_value(scope).unwrap_or(-1) {
        LOCK_OP_RUN => {
            let cb = idx_fn(scope, pack, 1)?;
            let lock_v = pack
                .get_index(scope, 2)
                .unwrap_or_else(|| v8::null(scope).into());
            let res_fn = idx_fn(scope, pack, 3)?;
            let rej_fn = idx_fn(scope, pack, 4)?;
            let part_key = idx_str_lossy(scope, pack, 5).unwrap_or_default();
            let lock_id = pack
                .get_index(scope, 6)
                .and_then(|v| v.number_value(scope))
                .map(|n| n as u64)
                .unwrap_or(0);
            invoke_lock_cb_and_release(
                scope, global, cb, lock_v, res_fn, rej_fn, &part_key, lock_id,
            );
        }
        LOCK_OP_RELEASE_OK | LOCK_OP_RELEASE_ERR => {
            let settle_fn = idx_fn(scope, pack, 1)?;
            let part_key = idx_str_lossy(scope, pack, 2).unwrap_or_default();
            let lock_id = pack
                .get_index(scope, 3)
                .and_then(|v| v.number_value(scope))
                .map(|n| n as u64)
                .unwrap_or(0);
            if lock_id > 0 {
                let _ = crate::worker_bridge::with_realm_bridge(scope, |b| {
                    b.origin_ctx.locks.release(&part_key, lock_id);
                });
            }
            let _ = settle_fn.call(scope, global.into(), &[args.get(0)]);
        }
        LOCK_OP_ABORT => {
            let key_v = pack.get_index(scope, 1)?;
            let req_id = key_v.number_value(scope).map(|n| n as u64).unwrap_or(0);
            let part_key = idx_str_lossy(scope, pack, 2).unwrap_or_default();
            let sig_opt = pack.get_index(scope, 3).and_then(as_obj);
            let removed = crate::worker_bridge::with_realm_bridge(scope, |b| {
                b.origin_ctx.locks.abort_pending(&part_key, req_id)
            })
            .unwrap_or(false);
            if removed {
                let map = pending_locks_map(scope, global);
                if let Some(entry) = map.get(scope, key_v).and_then(as_arr) {
                    let _ = map.delete(scope, key_v);
                    if let Some(rej_fn) = idx_fn(scope, entry, 2) {
                        let reason = sig_opt
                            .and_then(|s| get_prop(scope, s, "reason"))
                            .unwrap_or_else(|| {
                                new_dom_exception(
                                    scope,
                                    "The lock request is aborted.",
                                    "AbortError",
                                )
                            });
                        let _ = rej_fn.call(scope, global.into(), &[reason]);
                    }
                }
            }
        }
        _ => {}
    }
});
