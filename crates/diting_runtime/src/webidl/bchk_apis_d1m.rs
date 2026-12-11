//! Phase D1m-1: Native `bchkAPIs` global faces, illegal-constructor interfaces,
//! singletons (`__diting_fragmentDirective`, `__diting_userActivation`,
//! `__diting_keyboard`), `globalThis.chrome`, `Notification`, and WebGL stubs.
//!
//! Replaces: `bchk_apis.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::{new_dom_exception, throw_type_error};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{make_native_fn, RawCb};

pub(crate) fn bchk_apis_d1m_external_refs() -> [RawCb; 12] {
    [
        cb_illegal_ctor,
        cb_bchk_ctor,
        cb_bchk_get,
        cb_bchk_set,
        cb_bchk_method,
        cb_make_geo_pos,
        cb_crop_from_el,
        cb_notif_req_perm,
        cb_chrome_load_times,
        cb_chrome_csi,
        cb_chrome_app_method,
        cb_noop,
    ]
}

fn p_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    match val {
        Some(v) => call_method(scope, pctor, "resolve", &[v]),
        None => call_method(scope, pctor, "resolve", &[]),
    }
}

fn p_reject_dom<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
) -> Option<Local<'s, v8::Value>> {
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let exc = new_dom_exception(scope, msg, "Error");
    call_method(scope, pctor, "reject", &[exc])
}

fn new_pending_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let noop = make_native_fn(scope, cb_noop, "", 0, None)?;
    pctor.new_instance(scope, &[noop.into()]).map(Into::into)
}

unsafe extern "C" fn cb_noop(_: *const FunctionCallbackInfo) {}

unsafe extern "C" fn cb_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let fixed = args.data();
    let msg = if fixed.is_string() {
        fixed.to_rust_string_lossy(scope)
    } else {
        let name = Local::<v8::Object>::try_from(args.new_target())
            .ok()
            .and_then(|o| get_prop(scope, o, "name"))
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "?".to_string());
        format!("Failed to construct '{name}': Illegal constructor")
    };
    throw_type_error(scope, &msg);
}

unsafe extern "C" fn cb_bchk_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    match kind {
        // 0: EyeDropper() / Notification()
        0 => rv.set(this.into()),
        // 1: MediaMetadata(init = {})
        1 => {
            let init = Local::<v8::Object>::try_from(args.get(0))
                .unwrap_or_else(|_| v8::Object::new(scope));
            for (k, prop) in [
                ("title", "_title"),
                ("artist", "_artist"),
                ("album", "_album"),
            ] {
                let v = get_prop(scope, init, k);
                let s = match v {
                    Some(val) if !val.is_undefined() => val.to_rust_string_lossy(scope),
                    _ => String::new(),
                };
                let sv = v8_str(scope, &s);
                set_prop(scope, this, prop, sv.into());
            }
            let art = get_prop(scope, init, "artwork")
                .filter(|v| v.is_array())
                .unwrap_or_else(|| v8::Array::new(scope, 0).into());
            set_prop(scope, this, "_artwork", art);
            rv.set(this.into());
        }
        // 2: PasswordCredential(data)
        2 => {
            if args.length() == 0 {
                throw_type_error(
                    scope,
                    "Failed to construct 'PasswordCredential': 1 argument required, but only 0 present.",
                );
                return;
            }
            let data_v = args.get(0);
            let Ok(data) = Local::<v8::Object>::try_from(data_v) else {
                throw_type_error(
                    scope,
                    "Failed to construct 'PasswordCredential': The provided value is not of type 'PasswordCredentialData'.",
                );
                return;
            };
            if data.is_function() {
                throw_type_error(
                    scope,
                    "Failed to construct 'PasswordCredential': The provided value is not of type 'PasswordCredentialData'.",
                );
                return;
            }
            let id_v = get_prop(scope, data, "id").unwrap_or_else(|| v8::undefined(scope).into());
            if id_v.is_undefined() {
                throw_type_error(
                    scope,
                    "Failed to construct 'PasswordCredential': 'id' cannot be undefined.",
                );
                return;
            }
            let pw_v =
                get_prop(scope, data, "password").unwrap_or_else(|| v8::undefined(scope).into());
            if pw_v.is_undefined() {
                throw_type_error(
                    scope,
                    "Failed to construct 'PasswordCredential': 'password' cannot be undefined.",
                );
                return;
            }
            let id_raw = id_v.to_rust_string_lossy(scope);
            let id_s = v8_str(scope, &id_raw);
            let name_v =
                get_prop(scope, data, "name").unwrap_or_else(|| v8::undefined(scope).into());
            let name_s = if name_v.is_undefined() {
                v8_str(scope, "")
            } else {
                let name_raw = name_v.to_rust_string_lossy(scope);
                v8_str(scope, &name_raw)
            };
            let pw_raw = pw_v.to_rust_string_lossy(scope);
            let pw_s = v8_str(scope, &pw_raw);
            let ty_s = v8_str(scope, "password");
            set_prop(scope, this, "_id", id_s.into());
            set_prop(scope, this, "_name", name_s.into());
            set_prop(scope, this, "_password", pw_s.into());
            set_prop(scope, this, "_type", ty_s.into());
            rv.set(this.into());
        }
        // 3: WebTransport(url, options)
        3 => {
            if args.length() == 0 {
                throw_type_error(
                    scope,
                    "Failed to construct 'WebTransport': 1 argument required, but only 0 present.",
                );
                return;
            }
            let href = {
                v8::tc_scope!(let tc, scope);
                let base = call_global(tc, global, "_docBase", &[])
                    .unwrap_or_else(|| v8::undefined(tc).into());
                get_prop(tc, global, "URL")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|u| u.new_instance(tc, &[args.get(0), base]))
                    .and_then(|u| get_prop(tc, u, "href"))
                    .map(|v| v.to_rust_string_lossy(tc))
            };
            let Some(href_s) = href else {
                throw_type_error(
                    scope,
                    "Failed to construct 'WebTransport': The provided value is not a valid URL.",
                );
                return;
            };
            let hv = v8_str(scope, &href_s);
            set_prop(scope, this, "_url", hv.into());
            rv.set(this.into());
        }
        // 4: WebSocketStream(url, options)
        4 => {
            if args.length() == 0 {
                throw_type_error(
                    scope,
                    "Failed to construct 'WebSocketStream': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(url_str_v) = args.get(0).to_string(scope) else {
                return;
            };
            let us_raw = url_str_v.to_rust_string_lossy(scope);
            let opts_arg = args.get(1);
            if !opts_arg.is_null_or_undefined() {
                if !opts_arg.is_object() {
                    throw_type_error(
                        scope,
                        "Failed to construct 'WebSocketStream': The provided value is not of type 'WebSocketStreamOptions'.",
                    );
                    return;
                }
                if let Ok(opts_obj) = Local::<v8::Object>::try_from(opts_arg) {
                    let Some(pv) = get_prop(scope, opts_obj, "protocols") else {
                        return;
                    };
                    if !pv.is_undefined() {
                        if !pv.is_object() || pv.is_null() {
                            throw_type_error(
                                scope,
                                "Failed to construct 'WebSocketStream': Failed to read the 'protocols' property from 'WebSocketStreamOptions': The provided value cannot be converted to a sequence.",
                            );
                            return;
                        }
                        let Ok(pobj) = Local::<v8::Object>::try_from(pv) else {
                            return;
                        };
                        let sym_iter = v8::Symbol::get_iterator(scope);
                        let Some(iter_fn_v) = pobj.get(scope, sym_iter.into()) else {
                            return;
                        };
                        let Ok(iter_fn) = Local::<v8::Function>::try_from(iter_fn_v) else {
                            throw_type_error(
                                scope,
                                "Failed to construct 'WebSocketStream': Failed to read the 'protocols' property from 'WebSocketStreamOptions': The provided value cannot be converted to a sequence.",
                            );
                            return;
                        };
                        let Some(iter_v) = iter_fn.call(scope, pobj.into(), &[]) else {
                            return;
                        };
                        let Ok(iter_obj) = Local::<v8::Object>::try_from(iter_v) else {
                            throw_type_error(
                                scope,
                                "Failed to construct 'WebSocketStream': Iterator result is not an object.",
                            );
                            return;
                        };
                        let mut seen = std::collections::HashSet::new();
                        loop {
                            let Some(next_fn_v) = get_prop(scope, iter_obj, "next") else {
                                return;
                            };
                            let Ok(next_fn) = Local::<v8::Function>::try_from(next_fn_v) else {
                                throw_type_error(
                                    scope,
                                    "Failed to construct 'WebSocketStream': Iterator next is not callable.",
                                );
                                return;
                            };
                            let Some(step_v) = next_fn.call(scope, iter_obj.into(), &[]) else {
                                return;
                            };
                            let Ok(step_obj) = Local::<v8::Object>::try_from(step_v) else {
                                throw_type_error(
                                    scope,
                                    "Failed to construct 'WebSocketStream': Iterator result is not an object.",
                                );
                                return;
                            };
                            let Some(done_v) = get_prop(scope, step_obj, "done") else {
                                return;
                            };
                            if done_v.boolean_value(scope) {
                                break;
                            }
                            let Some(val_v) = get_prop(scope, step_obj, "value") else {
                                return;
                            };
                            let Some(val_s) = val_v.to_string(scope) else {
                                return;
                            };
                            let p = val_s.to_rust_string_lossy(scope);
                            if !super::headers_api::is_http_token(&p) {
                                super::convert::throw_dom_exception(
                                    scope,
                                    &format!("Failed to construct 'WebSocketStream': The subprotocol '{p}' is invalid."),
                                    "SyntaxError",
                                );
                                return;
                            }
                            if !seen.insert(p.to_ascii_lowercase()) {
                                super::convert::throw_dom_exception(
                                    scope,
                                    &format!("Failed to construct 'WebSocketStream': The subprotocol '{p}' is duplicated."),
                                    "SyntaxError",
                                );
                                return;
                            }
                        }
                    }
                }
            }
            if let Some(wss) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let us = v8_str(scope, &us_raw);
                set_prop(scope, wss, "url", us.into());
                if let Some(p1) = new_pending_promise(scope, global) {
                    set_prop(scope, wss, "opened", p1);
                }
                if let Some(p2) = new_pending_promise(scope, global) {
                    set_prop(scope, wss, "closed", p2);
                }
            }
            rv.set(this.into());
        }
        _ => rv.set(this.into()),
    }
}

unsafe extern "C" fn cb_bchk_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    fn get_or_zero<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        this: Local<'_, v8::Object>,
        p: &str,
    ) -> Local<'s, v8::Value> {
        get_prop(sc, this, p)
            .filter(|v| !v.is_null_or_undefined())
            .unwrap_or_else(|| v8::Integer::new(sc, 0).into())
    }
    fn get_or_null<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        this: Local<'_, v8::Object>,
        p: &str,
    ) -> Local<'s, v8::Value> {
        get_prop(sc, this, p)
            .filter(|v| !v.is_null_or_undefined())
            .unwrap_or_else(|| v8::null(sc).into())
    }
    fn get_or_empty<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        this: Local<'_, v8::Object>,
        p: &str,
    ) -> Local<'s, v8::Value> {
        get_prop(sc, this, p)
            .filter(|v| v.boolean_value(sc))
            .unwrap_or_else(|| v8_str(sc, "").into())
    }
    fn get_bool_strict<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        this: Local<'_, v8::Object>,
        p: &str,
    ) -> Local<'s, v8::Value> {
        let b = get_prop(sc, this, p).is_some_and(|v| v.is_true());
        v8::Boolean::new(sc, b).into()
    }

    match kind {
        0 => rv.set(get_bool_strict(scope, this, "_hasBeenActive")),
        1 => rv.set(get_bool_strict(scope, this, "_isActive")),
        2 => {
            if let Some(v) = get_prop(scope, this, "_charging") {
                rv.set(v);
            }
        }
        3 => {
            if let Some(v) = get_prop(scope, this, "_chargingTime") {
                rv.set(v);
            }
        }
        4 => {
            if let Some(v) = get_prop(scope, this, "_dischargingTime") {
                rv.set(v);
            }
        }
        5 => {
            if let Some(v) = get_prop(scope, this, "_level") {
                rv.set(v);
            }
        }
        6 => rv.set(v8_str(scope, "default").into()),
        7 => rv.set(get_or_zero(scope, this, "_latitude")),
        8 => rv.set(get_or_zero(scope, this, "_longitude")),
        9 => rv.set(get_or_zero(scope, this, "_accuracy")),
        10 => rv.set(get_or_null(scope, this, "_altitude")),
        11 => rv.set(get_or_null(scope, this, "_altitudeAccuracy")),
        12 => rv.set(get_or_null(scope, this, "_heading")),
        13 => rv.set(get_or_null(scope, this, "_speed")),
        14 => {
            if let Some(v) = get_prop(scope, this, "_coords") {
                rv.set(v);
            }
        }
        15 => rv.set(get_or_zero(scope, this, "_timestamp")),
        16 => rv.set(get_or_empty(scope, this, "_deviceId")),
        17 => rv.set(get_or_empty(scope, this, "_kind")),
        18 => rv.set(get_or_empty(scope, this, "_label")),
        19 => rv.set(get_or_empty(scope, this, "_groupId")),
        20 => {
            if let Some(v) = get_prop(scope, this, "_title") {
                rv.set(v);
            }
        }
        21 => {
            if let Some(v) = get_prop(scope, this, "_artist") {
                rv.set(v);
            }
        }
        22 => {
            if let Some(v) = get_prop(scope, this, "_album") {
                rv.set(v);
            }
        }
        23 => {
            if let Some(v) = get_prop(scope, this, "_artwork") {
                rv.set(v);
            }
        }
        24 => {
            if let Some(v) = get_prop(scope, this, "_name") {
                rv.set(v);
            }
        }
        25 => {
            if let Some(v) = get_prop(scope, this, "_password") {
                rv.set(v);
            }
        }
        26 => rv.set(v8_str(scope, "").into()),
        27 => rv.set(get_bool_strict(scope, this, "_userVisibleOnly")),
        28 => rv.set(get_or_null(scope, this, "_applicationServerKey")),
        29 => rv.set(get_or_null(scope, this, "_track")),
        30 => rv.set(get_or_empty(scope, this, "_id")),
        31 => rv.set(get_or_zero(scope, this, "_startTime")),
        32 => rv.set(get_or_zero(scope, this, "_endTime")),
        33 => rv.set(get_bool_strict(scope, this, "_pauseOnExit")),
        34 => rv.set(get_or_zero(scope, this, "_creationTime")),
        35 => rv.set(get_or_zero(scope, this, "_totalVideoFrames")),
        36 => rv.set(get_or_zero(scope, this, "_droppedVideoFrames")),
        37 => rv.set(get_or_zero(scope, this, "_corruptedVideoFrames")),
        // ViewTransition lazy resolved promises
        38..=40 => {
            let slot = match kind {
                38 => "_ucd",
                39 => "_readyP",
                _ => "_fin",
            };
            if let Some(v) = get_prop(scope, this, slot).filter(|v| v.boolean_value(scope)) {
                rv.set(v);
            } else if let Some(p) = p_resolve(scope, global, None) {
                set_prop(scope, this, slot, p);
                rv.set(p);
            }
        }
        // WebTransport lazy pending promises
        41 | 42 => {
            let slot = if kind == 41 { "_ready" } else { "_closedP" };
            if let Some(v) = get_prop(scope, this, slot).filter(|v| v.boolean_value(scope)) {
                rv.set(v);
            } else if let Some(p) = new_pending_promise(scope, global) {
                set_prop(scope, this, slot, p);
                rv.set(p);
            }
        }
        // WebTransport.datagrams
        43 => {
            if let Some(v) = get_prop(scope, this, "_datagrams").filter(|v| v.boolean_value(scope))
            {
                rv.set(v);
            } else {
                let dg = v8::Object::new(scope);
                if let Some(rs) = get_prop(scope, global, "ReadableStream")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|c| c.new_instance(scope, &[]))
                {
                    set_prop(scope, dg, "readable", rs.into());
                }
                if let Some(ws) = get_prop(scope, global, "WritableStream")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|c| c.new_instance(scope, &[]))
                {
                    set_prop(scope, dg, "writable", ws.into());
                }
                set_prop(scope, this, "_datagrams", dg.into());
                rv.set(dg.into());
            }
        }
        44 => rv.set(v8_str(scope, "pending").into()),
        45 => rv.set_null(),
        46 => rv.set(get_or_empty(scope, this, "_name")),
        47 => {
            let sz = get_prop(scope, this, "_set")
                .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                .map(|s| s.size() as i32)
                .unwrap_or(0);
            rv.set(v8::Integer::new(scope, sz).into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_bchk_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let this = args.this();
    let v = args.get(0);
    match kind {
        20 => {
            let raw = v.to_rust_string_lossy(scope);
            let s = v8_str(scope, &raw);
            set_prop(scope, this, "_title", s.into());
        }
        21 => {
            let raw = v.to_rust_string_lossy(scope);
            let s = v8_str(scope, &raw);
            set_prop(scope, this, "_artist", s.into());
        }
        22 => {
            let raw = v.to_rust_string_lossy(scope);
            let s = v8_str(scope, &raw);
            set_prop(scope, this, "_album", s.into());
        }
        23 => {
            let a: Local<v8::Value> = if v.is_array() {
                v
            } else {
                v8::Array::new(scope, 0).into()
            };
            set_prop(scope, this, "_artwork", a);
        }
        30 => {
            let raw = v.to_rust_string_lossy(scope);
            let s = v8_str(scope, &raw);
            set_prop(scope, this, "_id", s.into());
        }
        31 | 32 => {
            let n = v.number_value(scope).unwrap_or(f64::NAN);
            let nv = v8::Number::new(scope, n);
            set_prop(
                scope,
                this,
                if kind == 31 { "_startTime" } else { "_endTime" },
                nv.into(),
            );
        }
        33 => {
            let bv = v8::Boolean::new(scope, v.boolean_value(scope));
            set_prop(scope, this, "_pauseOnExit", bv.into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_bchk_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    match kind {
        // 0: Keyboard.getLayoutMap()
        0 => {
            let m = v8::Map::new(scope);
            if let Some(p) = p_resolve(scope, global, Some(m.into())) {
                rv.set(p);
            }
        }
        // 1: Keyboard.lock()
        1 => {
            if let Some(p) = p_resolve(scope, global, None) {
                rv.set(p);
            }
        }
        // 2: LaunchQueue.setConsumer(cb)
        2 => {
            set_prop(scope, this, "_consumer", args.get(0));
        }
        // 3: EyeDropper.open / WebTransport.create*Stream -> reject NotAllowedError
        3 => {
            if let Some(p) = p_reject_dom(scope, global, "NotAllowedError") {
                rv.set(p);
            }
        }
        // 4: MediaDeviceInfo.toJSON()
        4 => {
            let o = v8::Object::new(scope);
            for k in ["deviceId", "groupId", "kind", "label"] {
                if let Some(v) = get_prop(scope, this, k) {
                    set_prop(scope, o, k, v);
                }
            }
            rv.set(o.into());
        }
        // 5: return false (Scheduling.isInputPending / CustomStateSet.has / delete)
        5 => rv.set(v8::Boolean::new(scope, false).into()),
        // 6: return this (CustomStateSet.add)
        6 => rv.set(this.into()),
        // 7: empty iterator (CustomStateSet.entries/keys/values/Symbol.iterator)
        7 => {
            let empty = v8::Array::new(scope, 0);
            let sym = v8::Symbol::get_iterator(scope);
            if let Some(it_fn) = empty
                .get(scope, sym.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(it) = it_fn.call(scope, empty.into(), &[]) {
                    rv.set(it);
                }
            }
        }
        // 8: AudioNode.connect(dest)
        8 => rv.set(args.get(0)),
        // 9: CustomStateSet.add(val)
        9 => {
            if let Some(set) =
                get_prop(scope, this, "_set").and_then(|v| Local::<v8::Set>::try_from(v).ok())
            {
                let s = args.get(0).to_rust_string_lossy(scope);
                let sv = v8_str(scope, &s);
                let _ = set.add(scope, sv.into());
                if let Some(el) =
                    get_prop(scope, this, "_el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    super::face_d1q::dom_cmd_nid(scope, global, el, "ce_state_add", &s);
                }
            }
            rv.set(this.into());
        }
        // 10: CustomStateSet.has(val)
        10 => {
            let ok = get_prop(scope, this, "_set")
                .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                .and_then(|set| {
                    let s = args.get(0).to_rust_string_lossy(scope);
                    let sv = v8_str(scope, &s);
                    set.has(scope, sv.into())
                })
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, ok).into());
        }
        // 11: CustomStateSet.delete(val)
        11 => {
            let ok = get_prop(scope, this, "_set")
                .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                .and_then(|set| {
                    let s = args.get(0).to_rust_string_lossy(scope);
                    let sv = v8_str(scope, &s);
                    let del = set.delete(scope, sv.into())?;
                    if del {
                        if let Some(el) = get_prop(scope, this, "_el")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            super::face_d1q::dom_cmd_nid(scope, global, el, "ce_state_del", &s);
                        }
                    }
                    Some(del)
                })
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, ok).into());
        }
        // 12: CustomStateSet.clear()
        12 => {
            if let Some(set) =
                get_prop(scope, this, "_set").and_then(|v| Local::<v8::Set>::try_from(v).ok())
            {
                set.clear();
                if let Some(el) =
                    get_prop(scope, this, "_el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    super::face_d1q::dom_cmd_nid(scope, global, el, "ce_state_clear", "");
                }
            }
        }
        // 13: CustomStateSet.forEach(cb, thisArg)
        13 => {
            if let Some(set) =
                get_prop(scope, this, "_set").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, set, "forEach", &[args.get(0), args.get(1)]);
            }
        }
        // 14: entries, 15: keys, 16: values / Symbol.iterator
        14..=16 => {
            let m = match kind {
                14 => "entries",
                15 => "keys",
                _ => "values",
            };
            if let Some(set) =
                get_prop(scope, this, "_set").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(it) = call_method(scope, set, m, &[]) {
                    rv.set(it);
                    return;
                }
            }
            let empty = v8::Array::new(scope, 0);
            let sym = v8::Symbol::get_iterator(scope);
            if let Some(it_fn) = empty
                .get(scope, sym.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(it) = it_fn.call(scope, empty.into(), &[]) {
                    rv.set(it);
                }
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_make_geo_pos(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let (Some(cp), Some(pp)) = (
        get_prop(scope, global, "GeolocationCoordinates")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype")),
        get_prop(scope, global, "GeolocationPosition")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype")),
    ) else {
        return;
    };
    let (Some(coords), Some(pos)) = (
        call_method(scope, oc, "create", &[cp]).and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        call_method(scope, oc, "create", &[pp]).and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    set_prop(scope, coords, "_latitude", args.get(0));
    set_prop(scope, coords, "_longitude", args.get(1));
    set_prop(scope, coords, "_accuracy", args.get(2));
    set_prop(scope, pos, "_coords", coords.into());
    let now = get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    set_prop(scope, pos, "_timestamp", now);
    rv.set(pos.into());
}

unsafe extern "C" fn cb_crop_from_el(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let (Some(oc), Some(cp)) = (
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, global, "CropTarget")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype")),
    ) {
        if let Some(o) = call_method(scope, oc, "create", &[cp]) {
            rv.set(o);
        }
    }
}

unsafe extern "C" fn cb_notif_req_perm(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let perm = get_prop(scope, global, "Notification")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|n| get_prop(scope, n, "permission"))
        .unwrap_or_else(|| v8_str(scope, "default").into());
    if let Some(p) = p_resolve(scope, global, Some(perm)) {
        rv.set(p);
    }
}

fn fp_rand(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, seed: i32) -> f64 {
    let sv = v8::Integer::new(scope, seed);
    call_global(scope, global, "_fpRand", &[sv.into()])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.5)
}

fn date_now(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

unsafe extern "C" fn cb_chrome_load_times(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let t = date_now(scope, global) / 1000.0;
    let request = t - 0.5 - fp_rand(scope, global, 611) * 0.5;
    let start_load = request + 0.05 + fp_rand(scope, global, 612) * 0.02;
    let commit = request + 0.3 + fp_rand(scope, global, 613) * 0.4;
    let finish_doc = commit + 0.1 + fp_rand(scope, global, 614) * 0.2;
    let finish = finish_doc + 0.05 + fp_rand(scope, global, 615) * 0.1;
    let first_paint = commit + 0.03 + fp_rand(scope, global, 616) * 0.1;
    let nav_types = ["BackForward", "Reload", "Link", "Other"];
    let nav_idx = ((fp_rand(scope, global, 617) * 4.0).floor() as usize).min(3);

    let o = v8::Object::new(scope);
    for (k, val) in [
        ("requestTime", request),
        ("startLoadTime", start_load * 1000.0),
        ("commitLoadTime", commit * 1000.0),
        ("finishDocumentLoadTime", finish_doc * 1000.0),
        ("finishLoadTime", finish * 1000.0),
        ("firstPaintTime", first_paint * 1000.0),
        ("firstPaintAfterLoadTime", 0.0),
    ] {
        let nv = v8::Number::new(scope, val);
        set_prop(scope, o, k, nv.into());
    }
    let nt = v8_str(scope, nav_types[nav_idx]);
    let fl = v8::Boolean::new(scope, false);
    let h11 = v8_str(scope, "http/1.1");
    set_prop(scope, o, "navigationType", nt.into());
    set_prop(scope, o, "wasFetchedViaSpdy", fl.into());
    set_prop(scope, o, "wasNpnNegotiated", fl.into());
    set_prop(scope, o, "npnNegotiatedProtocol", h11.into());
    set_prop(scope, o, "wasAlternateProtocolAvailable", fl.into());
    set_prop(scope, o, "connectionInfo", h11.into());
    rv.set(o.into());
}

unsafe extern "C" fn cb_chrome_csi(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let t = date_now(scope, global);
    let start_e = t - (100.0 + fp_rand(scope, global, 610) * 200.0).floor();
    let o = v8::Object::new(scope);
    let v0 = v8::Number::new(scope, start_e);
    let v1 = v8::Number::new(scope, t);
    let v2 = v8::Integer::new(scope, 0);
    let v3 = v8::Integer::new(scope, 5);
    set_prop(scope, o, "startE", v0.into());
    set_prop(scope, o, "onloadT", v1.into());
    set_prop(scope, o, "pageT", v2.into());
    set_prop(scope, o, "tran", v3.into());
    rv.set(o.into());
}

unsafe extern "C" fn cb_chrome_app_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    match args.data().int32_value(scope).unwrap_or(0) {
        0 => rv.set_null(),
        1 => rv.set(v8::Boolean::new(scope, false).into()),
        2 => rv.set(v8_str(scope, "disabled").into()),
        _ => rv.set(v8_str(scope, "cannot_run").into()),
    }
}

fn def_class_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    ctor_cb: RawCb,
    len: i32,
    data: Local<'s, v8::Value>,
) -> Local<'s, v8::Object> {
    let ctor = mk_ctor(scope, ctor_cb, name, len, data);
    set_prop(scope, global, name, ctor.into());
    get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap()
}

fn def_proto_method(
    scope: &mut v8::PinScope<'_, '_>,
    oc: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    len: i32,
    cb: RawCb,
    data: i32,
) {
    let dv: Local<v8::Value> = v8::Integer::new(scope, data).into();
    let f = mk_fn(scope, cb, name, len, dv);
    let desc = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, desc, "value", f.into());
    set_prop(scope, desc, "writable", tv.into());
    set_prop(scope, desc, "enumerable", fl.into());
    set_prop(scope, desc, "configurable", tv.into());
    let ks = v8_str(scope, name);
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[proto.into(), ks.into(), desc.into()],
    );
}

fn def_proto_acc(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    kind: i32,
    rw: bool,
) {
    let dv: Local<v8::Value> = v8::Integer::new(scope, kind).into();
    def_acc_data(
        scope,
        proto,
        name,
        cb_bchk_get,
        if rw { Some(cb_bchk_set) } else { None },
        Some(dv),
    );
}

pub fn install_bchk_apis(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    // FragmentDirective
    let fd_p = def_class_proto(
        scope,
        global,
        "FragmentDirective",
        cb_illegal_ctor,
        0,
        undef,
    );
    if let Some(fd_inst) = call_method(scope, oc, "create", &[fd_p.into()]) {
        install_hidden_val(scope, global, "__diting_fragmentDirective", fd_inst);
    }

    // UserActivation
    let ua_p = def_class_proto(scope, global, "UserActivation", cb_illegal_ctor, 0, undef);
    def_proto_acc(scope, ua_p, "hasBeenActive", 0, false);
    def_proto_acc(scope, ua_p, "isActive", 1, false);
    if let Some(ua_inst) = call_method(scope, oc, "create", &[ua_p.into()]) {
        install_hidden_val(scope, global, "__diting_userActivation", ua_inst);
    }

    // Keyboard
    let kb_p = def_class_proto(scope, global, "Keyboard", cb_illegal_ctor, 0, undef);
    def_proto_method(scope, oc, kb_p, "getLayoutMap", 0, cb_bchk_method, 0);
    def_proto_method(scope, oc, kb_p, "lock", 0, cb_bchk_method, 1);
    def_proto_method(scope, oc, kb_p, "unlock", 0, cb_noop, 0);
    if let Some(kb_inst) = call_method(scope, oc, "create", &[kb_p.into()]) {
        install_hidden_val(scope, global, "__diting_keyboard", kb_inst);
    }

    // LaunchQueue
    let lq_p = def_class_proto(scope, global, "LaunchQueue", cb_illegal_ctor, 0, undef);
    def_proto_method(scope, oc, lq_p, "setConsumer", 1, cb_bchk_method, 2);

    // BatteryManager (+ EventTarget chain relink)
    let bm_p = def_class_proto(scope, global, "BatteryManager", cb_illegal_ctor, 0, undef);
    for (n, k) in [
        ("charging", 2),
        ("chargingTime", 3),
        ("dischargingTime", 4),
        ("level", 5),
    ] {
        def_proto_acc(scope, bm_p, n, k, false);
    }
    if let Some(et_p) = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        let _ = call_method(scope, oc, "setPrototypeOf", &[bm_p.into(), et_p]);
    }

    // AudioSinkInfo
    let asi_p = def_class_proto(scope, global, "AudioSinkInfo", cb_illegal_ctor, 0, undef);
    def_proto_acc(scope, asi_p, "type", 6, false);

    // EyeDropper
    let d0: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let ed_p = def_class_proto(scope, global, "EyeDropper", cb_bchk_ctor, 0, d0);
    def_proto_method(scope, oc, ed_p, "open", 1, cb_bchk_method, 3);

    // GPUSupportedLimits
    let _ = def_class_proto(
        scope,
        global,
        "GPUSupportedLimits",
        cb_illegal_ctor,
        0,
        undef,
    );

    // GeolocationCoordinates / GeolocationPosition
    let gc_p = def_class_proto(
        scope,
        global,
        "GeolocationCoordinates",
        cb_illegal_ctor,
        0,
        undef,
    );
    for (n, k) in [
        ("latitude", 7),
        ("longitude", 8),
        ("accuracy", 9),
        ("altitude", 10),
        ("altitudeAccuracy", 11),
        ("heading", 12),
        ("speed", 13),
    ] {
        def_proto_acc(scope, gc_p, n, k, false);
    }
    let gp_p = def_class_proto(
        scope,
        global,
        "GeolocationPosition",
        cb_illegal_ctor,
        0,
        undef,
    );
    def_proto_acc(scope, gp_p, "coords", 14, false);
    def_proto_acc(scope, gp_p, "timestamp", 15, false);
    let f_geo = make_native_fn(scope, cb_make_geo_pos, "", 3, None).unwrap();
    set_prop(
        scope,
        global,
        "__diting_makeGeolocationPosition",
        f_geo.into(),
    );

    // MediaDeviceInfo
    let mdi_p = def_class_proto(scope, global, "MediaDeviceInfo", cb_illegal_ctor, 0, undef);
    for (n, k) in [
        ("deviceId", 16),
        ("kind", 17),
        ("label", 18),
        ("groupId", 19),
    ] {
        def_proto_acc(scope, mdi_p, n, k, false);
    }
    def_proto_method(scope, oc, mdi_p, "toJSON", 0, cb_bchk_method, 4);

    // MediaMetadata
    let d1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    let mm_p = def_class_proto(scope, global, "MediaMetadata", cb_bchk_ctor, 0, d1);
    for (n, k) in [
        ("title", 20),
        ("artist", 21),
        ("album", 22),
        ("artwork", 23),
    ] {
        def_proto_acc(scope, mm_p, n, k, true);
    }

    // MediaSourceHandle
    let _ = def_class_proto(
        scope,
        global,
        "MediaSourceHandle",
        cb_illegal_ctor,
        0,
        undef,
    );

    // PasswordCredential
    let d2: Local<v8::Value> = v8::Integer::new(scope, 2).into();
    let pc_p = def_class_proto(scope, global, "PasswordCredential", cb_bchk_ctor, 1, d2);
    for (n, k) in [("name", 24), ("password", 25), ("iconURL", 26)] {
        def_proto_acc(scope, pc_p, n, k, false);
    }

    // PushSubscriptionOptions
    let pso_p = def_class_proto(
        scope,
        global,
        "PushSubscriptionOptions",
        cb_illegal_ctor,
        0,
        undef,
    );
    def_proto_acc(scope, pso_p, "userVisibleOnly", 27, false);
    def_proto_acc(scope, pso_p, "applicationServerKey", 28, false);

    // Scheduling
    let sch_p = def_class_proto(scope, global, "Scheduling", cb_illegal_ctor, 0, undef);
    def_proto_method(scope, oc, sch_p, "isInputPending", 0, cb_bchk_method, 5);

    // TextTrackCue
    let ttc_p = def_class_proto(scope, global, "TextTrackCue", cb_illegal_ctor, 0, undef);
    def_proto_acc(scope, ttc_p, "track", 29, false);
    for (n, k) in [
        ("id", 30),
        ("startTime", 31),
        ("endTime", 32),
        ("pauseOnExit", 33),
    ] {
        def_proto_acc(scope, ttc_p, n, k, true);
    }

    // VideoPlaybackQuality
    let vpq_p = def_class_proto(
        scope,
        global,
        "VideoPlaybackQuality",
        cb_illegal_ctor,
        0,
        undef,
    );
    for (n, k) in [
        ("creationTime", 34),
        ("totalVideoFrames", 35),
        ("droppedVideoFrames", 36),
        ("corruptedVideoFrames", 37),
    ] {
        def_proto_acc(scope, vpq_p, n, k, false);
    }

    // ViewTransition
    let vt_p = def_class_proto(scope, global, "ViewTransition", cb_illegal_ctor, 0, undef);
    for (n, k) in [("updateCallbackDone", 38), ("ready", 39), ("finished", 40)] {
        def_proto_acc(scope, vt_p, n, k, false);
    }
    def_proto_method(scope, oc, vt_p, "skipTransition", 0, cb_noop, 0);

    // WebGLObject
    let _ = def_class_proto(scope, global, "WebGLObject", cb_illegal_ctor, 0, undef);

    // WebTransport
    let d3: Local<v8::Value> = v8::Integer::new(scope, 3).into();
    let wt_p = def_class_proto(scope, global, "WebTransport", cb_bchk_ctor, 2, d3);
    for (n, k) in [
        ("ready", 41),
        ("closed", 42),
        ("datagrams", 43),
        ("reliability", 44),
        ("responseHeaders", 45),
    ] {
        def_proto_acc(scope, wt_p, n, k, false);
    }
    def_proto_method(scope, oc, wt_p, "close", 0, cb_noop, 0);
    def_proto_method(
        scope,
        oc,
        wt_p,
        "createBidirectionalStream",
        0,
        cb_bchk_method,
        3,
    );
    def_proto_method(
        scope,
        oc,
        wt_p,
        "createUnidirectionalStream",
        0,
        cb_bchk_method,
        3,
    );

    // WebSocketStream
    let d4: Local<v8::Value> = v8::Integer::new(scope, 4).into();
    let wss_p = def_class_proto(scope, global, "WebSocketStream", cb_bchk_ctor, 2, d4);
    def_proto_method(scope, oc, wss_p, "close", 0, cb_noop, 0);

    // CSSCounterStyleRule / CSSFontPaletteValuesRule
    let csr_p = def_class_proto(
        scope,
        global,
        "CSSCounterStyleRule",
        cb_illegal_ctor,
        0,
        undef,
    );
    def_proto_acc(scope, csr_p, "name", 46, false);
    let cfp_p = def_class_proto(
        scope,
        global,
        "CSSFontPaletteValuesRule",
        cb_illegal_ctor,
        0,
        undef,
    );
    def_proto_acc(scope, cfp_p, "name", 46, false);

    // CropTarget
    let ct_ctor = mk_ctor(scope, cb_illegal_ctor, "CropTarget", 0, undef);
    let f_ct = make_native_fn(scope, cb_crop_from_el, "fromElement", 1, None).unwrap();
    set_prop(scope, ct_ctor.into(), "fromElement", f_ct.into());
    set_prop(scope, global, "CropTarget", ct_ctor.into());

    // CustomStateSet
    let css_p = def_class_proto(scope, global, "CustomStateSet", cb_illegal_ctor, 0, undef);
    def_proto_acc(scope, css_p, "size", 47, false);
    def_proto_method(scope, oc, css_p, "add", 0, cb_bchk_method, 9);
    def_proto_method(scope, oc, css_p, "has", 0, cb_bchk_method, 10);
    def_proto_method(scope, oc, css_p, "delete", 0, cb_bchk_method, 11);
    def_proto_method(scope, oc, css_p, "clear", 0, cb_bchk_method, 12);
    def_proto_method(scope, oc, css_p, "forEach", 0, cb_bchk_method, 13);
    for (m, k) in [("entries", 14), ("keys", 15), ("values", 16)] {
        def_proto_method(scope, oc, css_p, m, 0, cb_bchk_method, k);
    }
    let sym_it = v8::Symbol::get_iterator(scope);
    let d16: Local<v8::Value> = v8::Integer::new(scope, 16).into();
    let f_it = mk_fn(scope, cb_bchk_method, "[Symbol.iterator]", 0, d16);
    let desc = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, desc, "value", f_it.into());
    set_prop(scope, desc, "writable", tv.into());
    set_prop(scope, desc, "enumerable", fl.into());
    set_prop(scope, desc, "configurable", tv.into());
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[css_p.into(), sym_it.into(), desc.into()],
    );

    // AudioNode (guarded) + IIRFilterNode
    if get_prop(scope, global, "AudioNode").is_none_or(|v| v.is_undefined()) {
        let an_p = def_class_proto(scope, global, "AudioNode", cb_illegal_ctor, 0, undef);
        def_proto_method(scope, oc, an_p, "connect", 1, cb_bchk_method, 8);
        def_proto_method(scope, oc, an_p, "disconnect", 0, cb_noop, 0);
    }
    let iir_p = def_class_proto(scope, global, "IIRFilterNode", cb_illegal_ctor, 0, undef);
    def_proto_method(scope, oc, iir_p, "getFrequencyResponse", 0, cb_noop, 0);

    // globalThis.chrome (exact key order: loadTimes, csi, app)
    let chrome = v8::Object::new(scope);
    let lt_fn = mk_ctor(scope, cb_chrome_load_times, "", 0, undef);
    let csi_fn = mk_ctor(scope, cb_chrome_csi, "", 0, undef);
    let _ = call_global(scope, global, "__diting_markNative", &[lt_fn.into()]);
    let _ = call_global(scope, global, "__diting_markNative", &[csi_fn.into()]);
    set_prop(scope, chrome, "loadTimes", lt_fn.into());
    set_prop(scope, chrome, "csi", csi_fn.into());

    let app = v8::Object::new(scope);
    set_prop(scope, app, "isInstalled", fl.into());
    for (name, k) in [
        ("getDetails", 0),
        ("getIsInstalled", 1),
        ("installState", 2),
        ("runningState", 3),
    ] {
        let dv: Local<v8::Value> = v8::Integer::new(scope, k).into();
        let f = mk_fn(scope, cb_chrome_app_method, name, 0, dv);
        set_prop(scope, app, name, f.into());
    }
    let inst_st = v8::Object::new(scope);
    for (k, v) in [
        ("DISABLED", "disabled"),
        ("INSTALLED", "installed"),
        ("NOT_INSTALLED", "not_installed"),
    ] {
        let vs = v8_str(scope, v);
        set_prop(scope, inst_st, k, vs.into());
    }
    let run_st = v8::Object::new(scope);
    for (k, v) in [
        ("CANNOT_RUN", "cannot_run"),
        ("READY_TO_RUN", "ready_to_run"),
        ("RUNNING", "running"),
    ] {
        let vs = v8_str(scope, v);
        set_prop(scope, run_st, k, vs.into());
    }
    set_prop(scope, app, "InstallState", inst_st.into());
    set_prop(scope, app, "RunningState", run_st.into());
    set_prop(scope, chrome, "app", app.into());
    set_prop(scope, global, "chrome", chrome.into());

    // Notification
    let n_ctor = mk_ctor(scope, cb_bchk_ctor, "Notification", 0, d0);
    let perm_s = v8_str(scope, "default");
    let max_a = v8::Integer::new(scope, 2);
    let req_p = make_native_fn(scope, cb_notif_req_perm, "requestPermission", 0, None).unwrap();
    set_prop(scope, n_ctor.into(), "permission", perm_s.into());
    set_prop(scope, n_ctor.into(), "maxActions", max_a.into());
    set_prop(scope, n_ctor.into(), "requestPermission", req_p.into());
    if let Some(np) = get_prop(scope, n_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        def_proto_acc(scope, np, "image", 45, false);
    }
    let _ = call_global(scope, global, "__diting_markNative", &[n_ctor.into()]);
    let _ = call_global(scope, global, "__diting_markNative", &[req_p.into()]);
    set_prop(scope, global, "Notification", n_ctor.into());

    // WebGLRenderingContext / WebGL2RenderingContext illegal-ctor stubs
    let wgl_msg = v8_str(
        scope,
        "Failed to construct 'WebGLRenderingContext': Illegal constructor",
    );
    let wgl2_msg = v8_str(
        scope,
        "Failed to construct 'WebGL2RenderingContext': Illegal constructor",
    );
    let _ = def_class_proto(
        scope,
        global,
        "WebGLRenderingContext",
        cb_illegal_ctor,
        0,
        wgl_msg.into(),
    );
    let _ = def_class_proto(
        scope,
        global,
        "WebGL2RenderingContext",
        cb_illegal_ctor,
        0,
        wgl2_msg.into(),
    );
}
