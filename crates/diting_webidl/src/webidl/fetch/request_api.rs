//! Native WebIDL `Request` and `__diting_reqTake` (Phase C3c-3).

use super::fetchapi_api::{ctx_hctx, get_str, parse_url, set_str};
use super::fetchbody::{
    drain_body, extract_body, follow_signal, is_disturbed, is_locked, make_rec, own_stream,
};
use super::headers_api::{
    headers_add_raw, headers_copy, headers_has_raw, headers_make, is_cors_safelisted_ct,
    is_http_token,
};
use crate::webidl::core::convert::{dom_string, fail, illegal_invocation};
use crate::webidl::core::v8_helpers::{rv_opt, set_istr};
use crate::webidl::core::v8_util::{as_fn, as_obj, istr, webidl_cb};
use crate::webidl::core::value_families::{
    is_instance_of_global, reflect_construct, require_args, require_new,
};
use v8::Local;

const RPRE: &str = "Failed to construct 'Request'";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_req_getter, cb_req_take,
);

fn priv_req_slot<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:req_slot");
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn read_req_slot_opt<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let obj = as_obj(val)?;
    let pk = priv_req_slot(scope);
    obj.get_private(scope, pk).and_then(as_obj)
}

pub(crate) fn set_req_slot(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    slot: Local<'_, v8::Object>,
) {
    if let Some(obj) = as_obj(val) {
        let pk = priv_req_slot(scope);
        let _ = obj.set_private(scope, pk, slot.into());
    }
}

pub(crate) fn get_req_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(s) = read_req_slot_opt(scope, this) {
        return Some(s);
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

use super::blob_form::get_prop;

pub(crate) fn req_ctor_impl(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> Option<()> {
    if !require_new(scope, args, RPRE) {
        return None;
    }
    if !require_args(scope, args.length(), 1, RPRE) {
        return None;
    }
    let fctx = super::fetchapi_api::get_fctx(scope)?;
    let init = args.get(1);
    let init_obj = if init.is_undefined() || init.is_null() {
        v8::Object::new(scope)
    } else if init.is_object() || init.is_function() {
        let o = as_obj(init)?;
        o
    } else {
        fail(
            scope,
            "The provided value is not of type 'RequestInit'.",
            Some(RPRE),
        );
        return None;
    };

    let input = args.get(0);
    let from = read_req_slot_opt(scope, input);

    let (
        url,
        mut method,
        destination,
        mut referrer,
        mut referrer_policy,
        mut mode,
        mut credentials,
        mut cache,
        mut redirect,
        mut integrity,
        mut keepalive,
        mut is_reload_navigation,
        mut is_history_navigation,
    ) = if let Some(f) = from {
        let kk = istr(scope, b"keepalive");
        let ka = f
            .get(scope, kk.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let rk = istr(scope, b"isReloadNavigation");
        let is_rel = f
            .get(scope, rk.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let hk = istr(scope, b"isHistoryNavigation");
        let is_hist = f
            .get(scope, hk.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        (
            get_str(scope, f, "url"),
            get_str(scope, f, "method"),
            get_str(scope, f, "destination"),
            get_str(scope, f, "referrer"),
            get_str(scope, f, "referrerPolicy"),
            get_str(scope, f, "mode"),
            get_str(scope, f, "credentials"),
            get_str(scope, f, "cache"),
            get_str(scope, f, "redirect"),
            get_str(scope, f, "integrity"),
            ka,
            is_rel,
            is_hist,
        )
    } else {
        let raw = dom_string(scope, input, RPRE)?;
        let u = parse_url(scope, &raw, RPRE)?;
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
            return None;
        }
        (
            get_str(scope, u, "href"),
            "GET".to_string(),
            String::new(),
            "about:client".to_string(),
            String::new(),
            "cors".to_string(),
            "same-origin".to_string(),
            "default".to_string(),
            "follow".to_string(),
            String::new(),
            false,
            false,
            false,
        )
    };

    // RequestInit members in exact WebIDL lexicographic order.
    let body_v = get_prop(scope, init_obj, "body")?;
    let Ok(cache_opt) = read_req_enum(scope, init_obj, "cache") else {
        return None;
    };
    let Ok(cred_opt) = read_req_enum(scope, init_obj, "credentials") else {
        return None;
    };
    let Ok(duplex_opt) = read_req_enum(scope, init_obj, "duplex") else {
        return None;
    };
    let headers_init = get_prop(scope, init_obj, "headers")?;
    let int_v = get_prop(scope, init_obj, "integrity")?;
    let int_opt = if int_v.is_undefined() {
        None
    } else {
        let pre = format!("{RPRE}: Failed to read the 'integrity' property from 'RequestInit'");
        {
            let s = dom_string(scope, int_v, &pre)?;
            Some(s)
        }
    };
    let ka_v = get_prop(scope, init_obj, "keepalive")?;
    let meth_v = get_prop(scope, init_obj, "method")?;
    let meth_opt = if meth_v.is_undefined() {
        None
    } else {
        let pre = format!("{RPRE}: Failed to read the 'method' property from 'RequestInit'");
        {
            let s = dom_string(scope, meth_v, &pre)?;
            Some(s)
        }
    };
    let Ok(mode_opt) = read_req_enum(scope, init_obj, "mode") else {
        return None;
    };
    let Ok(prio_opt) = read_req_enum(scope, init_obj, "priority") else {
        return None;
    };
    let Ok(red_opt) = read_req_enum(scope, init_obj, "redirect") else {
        return None;
    };
    let ref_v = get_prop(scope, init_obj, "referrer")?;
    let ref_opt = if ref_v.is_undefined() {
        None
    } else {
        let pre = format!("{RPRE}: Failed to read the 'referrer' property from 'RequestInit'");
        {
            let s = dom_string(scope, ref_v, &pre)?;
            Some(s)
        }
    };
    let Ok(rp_opt) = read_req_enum(scope, init_obj, "referrerPolicy") else {
        return None;
    };
    let signal_v = get_prop(scope, init_obj, "signal")?;
    let win_v = get_prop(scope, init_obj, "window")?;

    // Fetch §5.4 step 14: if `init` is not empty (any RequestInit member is present),
    // reset mode from `"navigate"` to `"same-origin"` and clear reload/history flags.
    let init_non_empty = !body_v.is_undefined()
        || cache_opt.is_some()
        || cred_opt.is_some()
        || duplex_opt.is_some()
        || !headers_init.is_undefined()
        || int_opt.is_some()
        || !ka_v.is_undefined()
        || meth_opt.is_some()
        || mode_opt.is_some()
        || prio_opt.is_some()
        || red_opt.is_some()
        || ref_opt.is_some()
        || rp_opt.is_some()
        || !signal_v.is_undefined()
        || !win_v.is_undefined();
    if init_non_empty {
        if mode == "navigate" {
            mode = "same-origin".to_string();
        }
        is_reload_navigation = false;
        is_history_navigation = false;
    }

    if mode_opt.as_deref() == Some("navigate") {
        fail(
            scope,
            "Cannot construct a Request with a RequestInit whose mode member is set as 'navigate'.",
            Some(RPRE),
        );
        return None;
    }
    if let Some(m) = meth_opt {
        if !is_http_token(&m) {
            fail(
                scope,
                &format!("'{m}' is not a valid HTTP method."),
                Some(RPRE),
            );
            return None;
        }
        let up = m.to_ascii_uppercase();
        if matches!(up.as_str(), "CONNECT" | "TRACE" | "TRACK") {
            fail(
                scope,
                &format!("'{m}' HTTP method is unsupported."),
                Some(RPRE),
            );
            return None;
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
            let ru = parse_url(scope, &rf, RPRE)?;
            let global = scope.get_current_context().global(scope);
            let lk = istr(scope, b"location");
            let loc_origin = global
                .get(scope, lk.into())
                .and_then(as_obj)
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
        return None;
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
            return None;
        }
        let so = as_obj(signal_v)?;
        let fs = follow_signal(scope, so)?;
        fs
    } else if signal_v.is_undefined() && from.is_some() {
        let sk = istr(scope, b"signal");
        let prev_s = from.unwrap().get(scope, sk.into()).and_then(as_obj)?;
        let fs = follow_signal(scope, prev_s)?;
        fs
    } else {
        let ack = istr(scope, b"AbortController");
        let ac = global
            .get(scope, ack.into())
            .and_then(as_fn)
            .and_then(|f| f.new_instance(scope, &[]))?;
        let sk = istr(scope, b"signal");
        ac.get(scope, sk.into())
            .unwrap_or_else(|| v8::undefined(scope).into())
    };

    let hctx = ctx_hctx(scope, fctx)?;
    let guard = if mode == "no-cors" {
        "request-no-cors"
    } else {
        "request"
    };
    let headers = if !headers_init.is_undefined() {
        let h = headers_make(scope, hctx, headers_init, guard, RPRE)?;
        h
    } else if let Some(f) = from {
        let hk = istr(scope, b"headers");
        let fh = f.get(scope, hk.into()).and_then(as_obj)?;
        let h = headers_copy(scope, hctx, fh, Some(guard))?;
        h
    } else {
        let u: Local<v8::Value> = v8::undefined(scope).into();
        let h = headers_make(scope, hctx, u, guard, RPRE)?;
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
            return None;
        }
        let body_is_rs = is_instance_of_global(scope, global, body_v, "ReadableStream");
        if body_is_rs && duplex_opt.as_deref() != Some("half") {
            fail(
                scope,
                "RequestInit: duplex option is required when sending a body.",
                Some(RPRE),
            );
            return None;
        }
        if keepalive && body_is_rs {
            fail(
                scope,
                "Request with keepalive cannot have a ReadableStream body.",
                Some(RPRE),
            );
            return None;
        }
        let (body_o, ct) = extract_body(scope, body_v, RPRE)?;
        implied_ct = ct;
        make_rec(scope, body_o)
    } else if let Some(f) = from {
        let rk = istr(scope, b"rec");
        let bk = istr(scope, b"body");
        let from_rec = f.get(scope, rk.into()).and_then(as_obj);
        let from_body = from_rec
            .and_then(|r| r.get(scope, bk.into()))
            .and_then(as_obj);
        if let (Some(fr), Some(fb)) = (from_rec, from_body) {
            if matches!(method.as_str(), "GET" | "HEAD") {
                fail(
                    scope,
                    "Request with GET/HEAD method cannot have body.",
                    Some(RPRE),
                );
                return None;
            }
            let sk = istr(scope, b"stream");
            let from_is_stream = fb
                .get(scope, sk.into())
                .is_some_and(|v| !v.is_null_or_undefined());
            if keepalive && from_is_stream {
                fail(
                    scope,
                    "Request with keepalive cannot have a ReadableStream body.",
                    Some(RPRE),
                );
                return None;
            }
            if is_disturbed(scope, fr) || is_locked(scope, fr) {
                fail(
                    scope,
                    "Cannot construct a Request with a Request object that has already been used.",
                    Some(RPRE),
                );
                return None;
            }
            let uk = istr(scope, b"used");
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

    let self_v = reflect_construct(scope, global, "Object", &[], args.new_target())?;
    let slot = v8::Object::new(scope);
    set_str(scope, slot, "url", &url);
    set_str(scope, slot, "method", &method);
    set_str(scope, slot, "destination", &destination);
    set_str(scope, slot, "referrer", &referrer);
    set_str(scope, slot, "referrerPolicy", &referrer_policy);
    set_str(scope, slot, "mode", &mode);
    set_str(scope, slot, "credentials", &credentials);
    set_str(scope, slot, "cache", &cache);
    set_str(scope, slot, "redirect", &redirect);
    set_str(scope, slot, "integrity", &integrity);
    let kk = istr(scope, b"keepalive");
    let kav: Local<v8::Value> = v8::Boolean::new(scope, keepalive).into();
    slot.set(scope, kk.into(), kav);
    let rnk = istr(scope, b"isReloadNavigation");
    let rnv: Local<v8::Value> = v8::Boolean::new(scope, is_reload_navigation).into();
    slot.set(scope, rnk.into(), rnv);
    let hnk = istr(scope, b"isHistoryNavigation");
    let hnv: Local<v8::Value> = v8::Boolean::new(scope, is_history_navigation).into();
    slot.set(scope, hnk.into(), hnv);
    set_istr(scope, slot, b"headers", headers.into());
    set_istr(scope, slot, b"signal", signal);
    set_istr(scope, slot, b"rec", rec.into());
    set_req_slot(scope, self_v, slot);
    if url.len() >= 5 && url.as_bytes()[..5].eq_ignore_ascii_case(b"blob:") {
        if let Some(self_o) = as_obj(self_v) {
            let snap_k = istr(scope, b"_blobSnap");
            let inherited = as_obj(args.get(0))
                .and_then(|o| o.get(scope, snap_k.into()))
                .filter(|v| v.is_object());
            let snap = inherited.or_else(|| {
                let (co, cp) =
                    crate::webidl::worker::worker_core::context_partition_key(scope, global);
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
                let bk = istr(scope, b"_bytes");
                let tk = istr(scope, b"type");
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
    rv.set(self_v);
    Some(())
}

pub(crate) fn set_request_nav_meta(
    scope: &mut v8::PinScope<'_, '_>,
    req_val: Local<'_, v8::Value>,
    destination: &str,
    mode_opt: Option<&str>,
    is_reload: bool,
    is_history: bool,
) {
    let Some(slot) = read_req_slot_opt(scope, req_val) else {
        return;
    };
    set_str(scope, slot, "destination", destination);
    if let Some(m) = mode_opt {
        set_str(scope, slot, "mode", m);
    }
    let rnk = istr(scope, b"isReloadNavigation");
    let rnv: Local<v8::Value> = v8::Boolean::new(scope, is_reload).into();
    slot.set(scope, rnk.into(), rnv);
    let hnk = istr(scope, b"isHistoryNavigation");
    let hnv: Local<v8::Value> = v8::Boolean::new(scope, is_history).into();
    slot.set(scope, hnk.into(), hnv);
}

webidl_cb!(pub(crate) fn cb_req_getter(scope, args, mut rv) -> Option<()> {
    let tag_v = args.data();
    let s = get_req_slot(scope, args.this().into())?;
    if tag_v.is_string() {
        rv_opt(&mut rv, s.get(scope, tag_v));
        return None;
    }
    let rk = istr(scope, b"rec");
    match tag_v.int32_value(scope).unwrap_or(-1) {
        1 => rv.set(istr(scope, b"").into()),
        2 => rv.set(istr(scope, b"half").into()),
        3 => rv.set_bool(false),
        4 => rv.set(istr(scope, b"unknown").into()),
        5 => {
            let used = s
                .get(scope, rk.into())
                .and_then(as_obj)
                .map(|r| is_disturbed(scope, r))
                .unwrap_or(false);
            rv.set_bool(used);
        }
        6 => {
            if let Some(rec) = s.get(scope, rk.into()).and_then(as_obj) {
                rv_opt(&mut rv, own_stream(scope, rec));
            }
        }
        _ => {}
    }
});

webidl_cb!(pub(crate) fn cb_req_take(scope, args, mut rv) -> Option<()> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope);
    let req = args.get(0);
    let s = read_req_slot_opt(scope, req);
    let Some(s) = s else {
        let nv: Local<v8::Value> = v8::null(scope).into();
        resolver.resolve(scope, nv);
        rv.set(promise.into());
        return None;
    };
    let rk = istr(scope, b"rec");
    let bk = istr(scope, b"body");
    let Some(rec) = s.get(scope, rk.into()).and_then(as_obj) else {
        let nv: Local<v8::Value> = v8::null(scope).into();
        resolver.resolve(scope, nv);
        rv.set(promise.into());
        return None;
    };
    if rec
        .get(scope, bk.into())
        .map(|v| v.is_null())
        .unwrap_or(true)
    {
        let nv: Local<v8::Value> = v8::null(scope).into();
        resolver.resolve(scope, nv);
        rv.set(promise.into());
        return None;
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
        return None;
    }
    let uk = istr(scope, b"used");
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    rec.set(scope, uk.into(), tv);
    rv_opt(&mut rv, drain_body(scope, rec));
});
