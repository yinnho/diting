//! Native WebIDL `Request` and `__diting_reqTake` (Phase C3c-3).

use super::convert::{dom_string, fail, illegal_invocation};
use super::fetchapi_api::{ctx_hctx, ctx_obj, get_str, parse_url, set_str};
use super::fetchbody::{
    drain_body, extract_body, follow_signal, is_disturbed, is_locked, make_rec, own_stream,
};
use super::finalize_window::{read_patch_slot, wm_get, wm_set, RawCb};
use super::headers_api::{
    headers_add_raw, headers_copy, headers_has_raw, headers_make, is_cors_safelisted_ct,
    is_http_token,
};
use super::value_families::{is_instance_of_global, reflect_construct, require_args, require_new};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

const RPRE: &str = "Failed to construct 'Request'";

pub(crate) fn request_external_refs() -> [RawCb; 3] {
    [cb_req_ctor, cb_req_getter, cb_req_take]
}

pub(super) fn get_req_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    fctx: Local<'_, v8::Array>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if this.is_object() {
        if let Some(s) = ctx_obj(scope, fctx, 0)
            .and_then(|wm| wm_get(scope, wm, this))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(s);
        }
    }
    illegal_invocation(scope);
    None
}

fn read_req_enum(
    scope: &mut v8::PinScope<'_, '_>,
    init: Local<v8::Object>,
    k: &str,
) -> Result<Option<String>, ()> {
    let kk = v8::String::new(scope, k).unwrap();
    let Some(v) = init.get(scope, kk.into()) else {
        return Err(());
    };
    if v.is_undefined() {
        return Ok(None);
    }
    let fpre = format!("{RPRE}: Failed to read the '{k}' property from 'RequestInit'");
    let Some(s) = dom_string(scope, v, &fpre) else {
        return Err(());
    };
    let (allowed, ty_name): (&[&str], &str) = match k {
        "cache" => (
            &[
                "default",
                "no-store",
                "reload",
                "no-cache",
                "force-cache",
                "only-if-cached",
            ],
            "RequestCache",
        ),
        "credentials" => (&["omit", "same-origin", "include"], "RequestCredentials"),
        "duplex" => (&["half"], "RequestDuplex"),
        "mode" => (
            &["navigate", "same-origin", "no-cors", "cors"],
            "RequestMode",
        ),
        "priority" => (&["high", "low", "auto"], "FetchPriority"),
        "redirect" => (&["follow", "error", "manual"], "RequestRedirect"),
        "referrerPolicy" => (
            &[
                "",
                "no-referrer",
                "no-referrer-when-downgrade",
                "same-origin",
                "origin",
                "strict-origin",
                "origin-when-cross-origin",
                "strict-origin-when-cross-origin",
                "unsafe-url",
            ],
            "ReferrerPolicy",
        ),
        _ => (&[], ""),
    };
    if !allowed.contains(&s.as_str()) {
        fail(
            scope,
            &format!("The provided value '{s}' is not a valid enum value of type {ty_name}."),
            Some(&fpre),
        );
        return Err(());
    }
    Ok(Some(s))
}

use super::blob_form_d1e::get_prop;

pub(super) unsafe extern "C" fn cb_req_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    if !require_new(scope, &args, RPRE) {
        return;
    }
    if !require_args(scope, args.length(), 1, RPRE) {
        return;
    }
    let Some(fctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let init = args.get(1);
    let init_obj = if init.is_undefined() || init.is_null() {
        v8::Object::new(scope)
    } else if init.is_object() || init.is_function() {
        let Ok(o) = Local::<v8::Object>::try_from(init) else {
            return;
        };
        o
    } else {
        fail(
            scope,
            "The provided value is not of type 'RequestInit'.",
            Some(RPRE),
        );
        return;
    };

    let input = args.get(0);
    let from = input
        .is_object()
        .then(|| ctx_obj(scope, fctx, 0))
        .flatten()
        .and_then(|wm| wm_get(scope, wm, input))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());

    let (
        url,
        mut method,
        mut referrer,
        mut referrer_policy,
        mut mode,
        mut credentials,
        mut cache,
        mut redirect,
        mut integrity,
        mut keepalive,
    ) = if let Some(f) = from {
        let kk = v8::String::new(scope, "keepalive").unwrap();
        let ka = f
            .get(scope, kk.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        (
            get_str(scope, f, "url"),
            get_str(scope, f, "method"),
            get_str(scope, f, "referrer"),
            get_str(scope, f, "referrerPolicy"),
            get_str(scope, f, "mode"),
            get_str(scope, f, "credentials"),
            get_str(scope, f, "cache"),
            get_str(scope, f, "redirect"),
            get_str(scope, f, "integrity"),
            ka,
        )
    } else {
        let Some(raw) = dom_string(scope, input, RPRE) else {
            return;
        };
        let Some(u) = parse_url(scope, &raw, RPRE) else {
            return;
        };
        let un = get_str(scope, u, "username");
        let pw = get_str(scope, u, "password");
        if !un.is_empty() || !pw.is_empty() {
            fail(
                scope,
                &format!(
                    "Request cannot be constructed from a URL that includes credentials: {raw}"
                ),
                Some(RPRE),
            );
            return;
        }
        (
            get_str(scope, u, "href"),
            "GET".to_string(),
            "about:client".to_string(),
            String::new(),
            "cors".to_string(),
            "same-origin".to_string(),
            "default".to_string(),
            "follow".to_string(),
            String::new(),
            false,
        )
    };

    // RequestInit members in exact WebIDL lexicographic order.
    let Some(body_v) = get_prop(scope, init_obj, "body") else {
        return;
    };
    let Ok(cache_opt) = read_req_enum(scope, init_obj, "cache") else {
        return;
    };
    let Ok(cred_opt) = read_req_enum(scope, init_obj, "credentials") else {
        return;
    };
    let Ok(duplex_opt) = read_req_enum(scope, init_obj, "duplex") else {
        return;
    };
    let Some(headers_init) = get_prop(scope, init_obj, "headers") else {
        return;
    };
    let Some(int_v) = get_prop(scope, init_obj, "integrity") else {
        return;
    };
    let int_opt = if int_v.is_undefined() {
        None
    } else {
        let pre = format!("{RPRE}: Failed to read the 'integrity' property from 'RequestInit'");
        match dom_string(scope, int_v, &pre) {
            Some(s) => Some(s),
            None => return,
        }
    };
    let Some(ka_v) = get_prop(scope, init_obj, "keepalive") else {
        return;
    };
    let Some(meth_v) = get_prop(scope, init_obj, "method") else {
        return;
    };
    let meth_opt = if meth_v.is_undefined() {
        None
    } else {
        let pre = format!("{RPRE}: Failed to read the 'method' property from 'RequestInit'");
        match dom_string(scope, meth_v, &pre) {
            Some(s) => Some(s),
            None => return,
        }
    };
    let Ok(mode_opt) = read_req_enum(scope, init_obj, "mode") else {
        return;
    };
    let Ok(_) = read_req_enum(scope, init_obj, "priority") else {
        return;
    };
    let Ok(red_opt) = read_req_enum(scope, init_obj, "redirect") else {
        return;
    };
    let Some(ref_v) = get_prop(scope, init_obj, "referrer") else {
        return;
    };
    let ref_opt = if ref_v.is_undefined() {
        None
    } else {
        let pre = format!("{RPRE}: Failed to read the 'referrer' property from 'RequestInit'");
        match dom_string(scope, ref_v, &pre) {
            Some(s) => Some(s),
            None => return,
        }
    };
    let Ok(rp_opt) = read_req_enum(scope, init_obj, "referrerPolicy") else {
        return;
    };
    let Some(signal_v) = get_prop(scope, init_obj, "signal") else {
        return;
    };

    if mode_opt.as_deref() == Some("navigate") {
        fail(
            scope,
            "Cannot construct a Request with a RequestInit whose mode member is set as 'navigate'.",
            Some(RPRE),
        );
        return;
    }
    if let Some(m) = meth_opt {
        if !is_http_token(&m) {
            fail(
                scope,
                &format!("'{m}' is not a valid HTTP method."),
                Some(RPRE),
            );
            return;
        }
        let up = m.to_ascii_uppercase();
        if matches!(up.as_str(), "CONNECT" | "TRACE" | "TRACK") {
            fail(
                scope,
                &format!("'{m}' HTTP method is unsupported."),
                Some(RPRE),
            );
            return;
        }
        method = if matches!(
            up.as_str(),
            "DELETE" | "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT"
        ) {
            up
        } else {
            m
        };
    }
    if let Some(rf) = ref_opt {
        if rf.is_empty() || rf == "about:client" {
            referrer = rf;
        } else {
            let Some(ru) = parse_url(scope, &rf, RPRE) else {
                return;
            };
            let global = scope.get_current_context().global(scope);
            let lk = v8::String::new(scope, "location").unwrap();
            let loc_origin = global
                .get(scope, lk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .map(|o| get_str(scope, o, "origin"))
                .unwrap_or_default();
            referrer = if get_str(scope, ru, "origin") == loc_origin {
                get_str(scope, ru, "href")
            } else {
                "about:client".to_string()
            };
        }
    }
    if let Some(v) = rp_opt {
        referrer_policy = v;
    }
    if let Some(v) = mode_opt {
        mode = v;
    }
    if let Some(v) = cred_opt {
        credentials = v;
    }
    if let Some(v) = cache_opt {
        cache = v;
    }
    if let Some(v) = red_opt {
        redirect = v;
    }
    if let Some(v) = int_opt {
        integrity = v;
    }
    if !ka_v.is_undefined() {
        keepalive = ka_v.boolean_value(scope);
    }

    if mode == "no-cors" && !matches!(method.as_str(), "GET" | "HEAD" | "POST") {
        fail(
            scope,
            &format!("'{method}' is unsupported in no-cors mode."),
            Some(RPRE),
        );
        return;
    }

    let global = scope.get_current_context().global(scope);
    let signal = if !signal_v.is_null_or_undefined() {
        if !is_instance_of_global(scope, global, signal_v, "AbortSignal") {
            fail(
                scope,
                "Failed to convert value to 'AbortSignal'.",
                Some(&format!(
                    "{RPRE}: Failed to read the 'signal' property from 'RequestInit'"
                )),
            );
            return;
        }
        let Ok(so) = Local::<v8::Object>::try_from(signal_v) else {
            return;
        };
        let Some(fs) = follow_signal(scope, so) else {
            return;
        };
        fs
    } else if signal_v.is_undefined() && from.is_some() {
        let sk = v8::String::new(scope, "signal").unwrap();
        let Some(prev_s) = from
            .unwrap()
            .get(scope, sk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let Some(fs) = follow_signal(scope, prev_s) else {
            return;
        };
        fs
    } else {
        let ack = v8::String::new(scope, "AbortController").unwrap();
        let Some(ac) = global
            .get(scope, ack.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|f| f.new_instance(scope, &[]))
        else {
            return;
        };
        let sk = v8::String::new(scope, "signal").unwrap();
        ac.get(scope, sk.into())
            .unwrap_or_else(|| v8::undefined(scope).into())
    };

    let Some(hctx) = ctx_hctx(scope, fctx) else {
        return;
    };
    let guard = if mode == "no-cors" {
        "request-no-cors"
    } else {
        "request"
    };
    let headers = if !headers_init.is_undefined() {
        let Some(h) = headers_make(scope, hctx, headers_init, guard, RPRE) else {
            return;
        };
        h
    } else if let Some(f) = from {
        let hk = v8::String::new(scope, "headers").unwrap();
        let Some(fh) = f
            .get(scope, hk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let Some(h) = headers_copy(scope, hctx, fh, Some(guard)) else {
            return;
        };
        h
    } else {
        let u: Local<v8::Value> = v8::undefined(scope).into();
        let Some(h) = headers_make(scope, hctx, u, guard, RPRE) else {
            return;
        };
        h
    };

    let mut implied_ct: Option<String> = None;
    let rec = if !body_v.is_null_or_undefined() {
        if matches!(method.as_str(), "GET" | "HEAD") {
            fail(
                scope,
                "Request with GET/HEAD method cannot have body.",
                Some(RPRE),
            );
            return;
        }
        let body_is_rs = is_instance_of_global(scope, global, body_v, "ReadableStream");
        if body_is_rs && duplex_opt.as_deref() != Some("half") {
            fail(
                scope,
                "RequestInit: duplex option is required when sending a body.",
                Some(RPRE),
            );
            return;
        }
        if keepalive && body_is_rs {
            fail(
                scope,
                "Request with keepalive cannot have a ReadableStream body.",
                Some(RPRE),
            );
            return;
        }
        let Some((body_o, ct)) = extract_body(scope, body_v, RPRE) else {
            return;
        };
        implied_ct = ct;
        make_rec(scope, body_o)
    } else if let Some(f) = from {
        let rk = v8::String::new(scope, "rec").unwrap();
        let bk = v8::String::new(scope, "body").unwrap();
        let from_rec = f
            .get(scope, rk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let from_body = from_rec
            .and_then(|r| r.get(scope, bk.into()))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if let (Some(fr), Some(fb)) = (from_rec, from_body) {
            if matches!(method.as_str(), "GET" | "HEAD") {
                fail(
                    scope,
                    "Request with GET/HEAD method cannot have body.",
                    Some(RPRE),
                );
                return;
            }
            let sk = v8::String::new(scope, "stream").unwrap();
            let from_is_stream = fb
                .get(scope, sk.into())
                .is_some_and(|v| !v.is_null_or_undefined());
            if keepalive && from_is_stream {
                fail(
                    scope,
                    "Request with keepalive cannot have a ReadableStream body.",
                    Some(RPRE),
                );
                return;
            }
            if is_disturbed(scope, fr) || is_locked(scope, fr) {
                fail(
                    scope,
                    "Cannot construct a Request with a Request object that has already been used.",
                    Some(RPRE),
                );
                return;
            }
            let uk = v8::String::new(scope, "used").unwrap();
            let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
            fr.set(scope, uk.into(), tv);
            make_rec(scope, Some(fb))
        } else {
            make_rec(scope, None)
        }
    } else {
        make_rec(scope, None)
    };

    if let Some(ct) = implied_ct {
        if !headers_has_raw(scope, hctx, headers, "content-type")
            && (mode != "no-cors" || is_cors_safelisted_ct(&ct))
        {
            headers_add_raw(scope, hctx, headers, "content-type", &ct);
        }
    }

    let Some(self_v) = reflect_construct(scope, global, "Object", &[], args.new_target()) else {
        return;
    };
    let slot = v8::Object::new(scope);
    set_str(scope, slot, "url", &url);
    set_str(scope, slot, "method", &method);
    set_str(scope, slot, "referrer", &referrer);
    set_str(scope, slot, "referrerPolicy", &referrer_policy);
    set_str(scope, slot, "mode", &mode);
    set_str(scope, slot, "credentials", &credentials);
    set_str(scope, slot, "cache", &cache);
    set_str(scope, slot, "redirect", &redirect);
    set_str(scope, slot, "integrity", &integrity);
    let kk = v8::String::new(scope, "keepalive").unwrap();
    let kav: Local<v8::Value> = v8::Boolean::new(scope, keepalive).into();
    slot.set(scope, kk.into(), kav);
    let hk = v8::String::new(scope, "headers").unwrap();
    slot.set(scope, hk.into(), headers.into());
    let sk = v8::String::new(scope, "signal").unwrap();
    slot.set(scope, sk.into(), signal);
    let rk = v8::String::new(scope, "rec").unwrap();
    slot.set(scope, rk.into(), rec.into());
    if let Some(wm) = ctx_obj(scope, fctx, 0) {
        wm_set(scope, wm, self_v, slot.into());
    }
    if url.len() >= 5 && url.as_bytes()[..5].eq_ignore_ascii_case(b"blob:") {
        if let Ok(self_o) = Local::<v8::Object>::try_from(self_v) {
            let snap_k = v8::String::new(scope, "_blobSnap").unwrap();
            let inherited = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|o| o.get(scope, snap_k.into()))
                .filter(|v| v.is_object());
            let snap = inherited.or_else(|| {
                let (co, cp) = super::worker_d1m::context_partition_key(scope, global);
                let entry =
                    crate::worker_bridge::blob_registry_get_for_context(scope, &url, &co, &cp)?;
                let sb = v8::Object::new(scope);
                let ab = v8::ArrayBuffer::new(scope, entry.bytes.len());
                if !entry.bytes.is_empty() {
                    let store = ab.get_backing_store();
                    for (i, &b) in entry.bytes.iter().enumerate() {
                        store[i].set(b);
                    }
                }
                let u8a = v8::Uint8Array::new(scope, ab, 0, entry.bytes.len())?;
                let bk = v8::String::new(scope, "_bytes").unwrap();
                let tk = v8::String::new(scope, "type").unwrap();
                let tv = v8::String::new(scope, &entry.mime).unwrap();
                let _ = sb.set(scope, bk.into(), u8a.into());
                let _ = sb.set(scope, tk.into(), tv.into());
                Some(sb.into())
            });
            if let Some(sv) = snap {
                let _ = self_o.define_own_property(
                    scope,
                    snap_k.into(),
                    sv,
                    v8::PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(self_v);
}

pub(super) unsafe extern "C" fn cb_req_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(tag_v) = pair.get_index(scope, 0) else {
        return;
    };
    let Some(fctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(s) = get_req_slot(scope, fctx, args.this().into()) else {
        return;
    };
    if tag_v.is_string() {
        if let Some(v) = s.get(scope, tag_v) {
            rv.set(v);
        }
        return;
    }
    let rk = v8::String::new(scope, "rec").unwrap();
    match tag_v.int32_value(scope).unwrap_or(-1) {
        1 => rv.set(v8::String::new(scope, "").unwrap().into()),
        2 => rv.set(v8::String::new(scope, "half").unwrap().into()),
        3 => rv.set(v8::Boolean::new(scope, false).into()),
        4 => rv.set(v8::String::new(scope, "unknown").unwrap().into()),
        5 => {
            let used = s
                .get(scope, rk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .map(|r| is_disturbed(scope, r))
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, used).into());
        }
        6 => {
            if let Some(rec) = s
                .get(scope, rk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(st) = own_stream(scope, rec) {
                    rv.set(st);
                }
            }
        }
        _ => {}
    }
}

pub(super) unsafe extern "C" fn cb_req_take(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(fctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let promise = resolver.get_promise(scope);
    let req = args.get(0);
    let s = req
        .is_object()
        .then(|| ctx_obj(scope, fctx, 0))
        .flatten()
        .and_then(|wm| wm_get(scope, wm, req))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let Some(s) = s else {
        let nv: Local<v8::Value> = v8::null(scope).into();
        resolver.resolve(scope, nv);
        rv.set(promise.into());
        return;
    };
    let rk = v8::String::new(scope, "rec").unwrap();
    let bk = v8::String::new(scope, "body").unwrap();
    let Some(rec) = s
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        let nv: Local<v8::Value> = v8::null(scope).into();
        resolver.resolve(scope, nv);
        rv.set(promise.into());
        return;
    };
    if rec
        .get(scope, bk.into())
        .map(|v| v.is_null())
        .unwrap_or(true)
    {
        let nv: Local<v8::Value> = v8::null(scope).into();
        resolver.resolve(scope, nv);
        rv.set(promise.into());
        return;
    }
    if is_disturbed(scope, rec) || is_locked(scope, rec) {
        let msg = v8::String::new(
            scope,
            "Failed to execute 'fetch' on 'Window': Cannot construct a Request with a Request object that has already been used.",
        )
        .unwrap();
        let err = v8::Exception::type_error(scope, msg);
        resolver.reject(scope, err);
        rv.set(promise.into());
        return;
    }
    let uk = v8::String::new(scope, "used").unwrap();
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    rec.set(scope, uk.into(), tv);
    if let Some(dp) = drain_body(scope, rec) {
        rv.set(dp.into());
    }
}
