//! Native WebIDL `Notification` API (Phase C3a).
//! Replaces `platform/notification.impl.js`.

use crate::webidl::core::convert::{
    boolean, dom_string, enum_str, fail, illegal_invocation, throw_dom_exception, unsigned_long,
    unsigned_long_long, usv_string,
};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_map, as_obj, as_set, idx_fn, idx_str_lossy, install_priv_event_handlers,
    istr, priv_get_arr, priv_get_obj, priv_set, webidl_cb,
};
use crate::webidl::core::value_families::{
    build_sub_iface, call_method, define_method_on, parse_optional_dict, reflect_construct,
    require_args, require_new, seal_iface,
};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{define_accessor, make_native_fn};
use v8::{Local, Name, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_notif_ctor, cb_notif_field_get, cb_notif_close, cb_notif_perm_get, cb_notif_req_perm,
    cb_notif_fire_error, cb_notif_perm_cb,
);

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn object_freeze<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let ok = istr(scope, b"Object");
    if let Some(obj_ctor) = global.get(scope, ok.into()).and_then(as_obj) {
        if let Some(frozen) = call_method(scope, obj_ctor, "freeze", &[val]) {
            return frozen;
        }
    }
    val
}

pub(crate) fn call_event_state_trusted(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    ev: Local<v8::Value>,
) {
    let ek = istr(scope, b"_eventState");
    if let Some(f) = global.get(scope, ek.into()).and_then(as_fn) {
        let k: Local<v8::Value> = istr(scope, b"isTrusted").into();
        let t: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        let _ = f.call(scope, global.into(), &[ev, k, t]);
    }
}

fn resolve_url_against_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    raw: &str,
) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let dk = istr(scope, b"document");
    let base: Option<Local<v8::Value>> =
        global
            .get(scope, dk.into())
            .and_then(as_obj)
            .and_then(|doc| {
                let bk = istr(scope, b"baseURI");
                let uk = istr(scope, b"URL");
                let b = doc.get(scope, bk.into());
                if let Some(bv) = b {
                    if bv.boolean_value(scope) {
                        return Some(bv);
                    }
                }
                doc.get(scope, uk.into())
            });
    let url_k = istr(scope, b"URL");
    let Some(url_ctor) = global.get(scope, url_k.into()).and_then(as_fn) else {
        return String::new();
    };
    let raw_v: Local<v8::Value> = v8::String::new(scope, raw).unwrap().into();
    v8::tc_scope!(let tc, scope);
    let inst = if let Some(b) = base {
        url_ctor.new_instance(tc, &[raw_v, b])
    } else {
        url_ctor.new_instance(tc, &[raw_v])
    };
    let Some(u) = inst else {
        return String::new();
    };
    let hk = istr(tc, b"href");
    u.get(tc, hk.into())
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_default()
}

fn find_uncloneable<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'s, v8::Value>,
    depth: u32,
    seen: &mut Vec<Local<'s, v8::Object>>,
) -> Option<String> {
    if v.is_symbol() {
        // Calling `v.to_string(scope)` on a Symbol throws TypeError into `scope`
        // (ECMA-262 §7.1.17); format via `String(v)` inside a TryCatch so no
        // stray exception leaks ahead of the caller's `DataCloneError`.
        v8::tc_scope!(let tc, scope);
        let sk = istr(tc, b"String");
        let g = tc.get_current_context().global(tc);
        return g
            .get(tc, sk.into())
            .and_then(as_fn)
            .and_then(|f| f.call(tc, g.into(), &[v]))
            .map(|s| s.to_rust_string_lossy(tc));
    }
    if v.is_function() {
        v8::tc_scope!(let tc, scope);
        return v.to_string(tc).map(|s| s.to_rust_string_lossy(tc));
    }
    if !v.is_object() || v.is_null() || depth > 8 || seen.len() > 128 {
        return None;
    }
    let obj = as_obj(v)?;
    if seen.iter().any(|s| s.strict_equals(obj.into())) {
        return None;
    }
    seen.push(obj);
    if let Some(map) = as_map(v) {
        let arr = map.as_array(scope);
        for i in 0..arr.length() {
            if let Some(el) = arr.get_index(scope, i) {
                if let Some(bad) = find_uncloneable(scope, el, depth + 1, seen) {
                    return Some(bad);
                }
            }
        }
        return None;
    }
    if let Some(set) = as_set(v) {
        let arr = set.as_array(scope);
        for i in 0..arr.length() {
            if let Some(el) = arr.get_index(scope, i) {
                if let Some(bad) = find_uncloneable(scope, el, depth + 1, seen) {
                    return Some(bad);
                }
            }
        }
        return None;
    }
    if let Some(arr) = as_arr(v) {
        for i in 0..arr.length() {
            if let Some(el) = arr.get_index(scope, i) {
                if let Some(bad) = find_uncloneable(scope, el, depth + 1, seen) {
                    return Some(bad);
                }
            }
        }
        return None;
    }
    let keys = obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())?;
    for i in 0..keys.length() {
        if let Some(k) = keys.get_index(scope, i) {
            if let Some(el) = obj.get(scope, k) {
                if let Some(bad) = find_uncloneable(scope, el, depth + 1, seen) {
                    return Some(bad);
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Notification
// ---------------------------------------------------------------------------

const PRIV_NOTIF: &[u8] = b"diting#notif";
const NOTIF_HANDLERS: &[&str] = &["click", "show", "error", "close"];
#[rustfmt::skip]
const NOTIF_FIELDS: &[&str] = &[
    "title", "dir", "lang", "body", "tag", "icon", "badge", "vibrate", "timestamp", "renotify",
    "silent", "requireInteraction", "data", "actions",
];
const NOTIF_DIRS: &[&str] = &["auto", "ltr", "rtl"];

webidl_cb!(fn cb_notif_fire_error(scope, args) -> Option<()> {
    let n = as_obj(args.data())?;
    let global = scope.get_current_context().global(scope);
    let ek = istr(scope, b"Event");
    let ev_ctor = global.get(scope, ek.into()).and_then(as_fn)?;
    let err_s: Local<v8::Value> = istr(scope, b"error").into();
    let ev = ev_ctor.new_instance(scope, &[err_s])?;
    call_event_state_trusted(scope, global, ev.into());
    let _ = call_method(scope, n, "dispatchEvent", &[ev.into()]);
});

webidl_cb!(fn cb_notif_ctor(scope, args, mut rv) {
    const PRE: &str = "Failed to construct 'Notification'";
    if !require_new(scope, &args, PRE) || !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(perm_box) = priv_get_arr(scope, global, b"diting#s:notif_perm") else {
        return;
    };
    let Some(title) = dom_string(scope, args.get(0), PRE) else {
        return;
    };
    let Some(opt_obj) = parse_optional_dict(scope, args.get(1), "NotificationOptions", PRE) else {
        return;
    };
    let global = scope.get_current_context().global(scope);

    let mut actions_len: u32 = 0;
    let mut badge = String::new();
    let mut body = String::new();
    let mut data_raw: Local<v8::Value> = v8::undefined(scope).into();
    let mut dir: &str = "auto";
    let mut icon = String::new();
    let mut lang = String::new();
    let mut renotify = false;
    let mut require_interaction = false;
    let mut silent = false;
    let mut tag = String::new();
    let mut timestamp: Option<f64> = None;
    let mut vibrate_vals: Option<Vec<u32>> = None;

    if let Some(o) = opt_obj {
        let rd = |k: &str| {
            format!("{PRE}: Failed to read the '{k}' property from 'NotificationOptions'")
        };

        // WebIDL lexicographic read order:
        // actions, badge, body, data, dir, icon, image, lang, renotify,
        // requireInteraction, silent, tag, timestamp, vibrate
        let k = istr(scope, b"actions");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            let Some(items) = crate::webidl::fetch::blob_form::collect_iterable(scope, v) else {
                return;
            };
            actions_len = items.len() as u32;
        }

        let k = istr(scope, b"badge");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            let Some(s) = usv_string(scope, v, &rd("badge")) else {
                return;
            };
            badge = resolve_url_against_doc(scope, global, &s);
        }

        let k = istr(scope, b"body");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            let Some(s) = dom_string(scope, v, &rd("body")) else {
                return;
            };
            body = s;
        }

        let k = istr(scope, b"data");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        data_raw = v;

        let k = istr(scope, b"dir");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            let Some(d) = enum_str(scope, v, "NotificationDirection", NOTIF_DIRS, &rd("dir"))
            else {
                return;
            };
            dir = d;
        }

        let k = istr(scope, b"icon");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            let Some(s) = usv_string(scope, v, &rd("icon")) else {
                return;
            };
            icon = resolve_url_against_doc(scope, global, &s);
        }

        let k = istr(scope, b"image");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() && usv_string(scope, v, &rd("image")).is_none() {
            return;
        }

        let k = istr(scope, b"lang");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            let Some(s) = dom_string(scope, v, &rd("lang")) else {
                return;
            };
            lang = s;
        }

        let k = istr(scope, b"renotify");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        renotify = boolean(scope, v);

        let k = istr(scope, b"requireInteraction");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        require_interaction = boolean(scope, v);

        let k = istr(scope, b"silent");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        silent = boolean(scope, v);

        let k = istr(scope, b"tag");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            let Some(s) = dom_string(scope, v, &rd("tag")) else {
                return;
            };
            tag = s;
        }

        let k = istr(scope, b"timestamp");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            let Some(u) = unsigned_long_long(scope, v, &rd("timestamp")) else {
                return;
            };
            timestamp = Some(u as f64);
        }

        let k = istr(scope, b"vibrate");
        let Some(v) = o.get(scope, k.into()) else {
            return;
        };
        if !v.is_undefined() {
            let mut pat = Vec::new();
            let is_iter = if v.is_object() && !v.is_null() && !v.is_function() {
                if let Some(vo) = as_obj(v) {
                    let sym = v8::Symbol::get_iterator(scope);
                    vo.get(scope, sym.into()).is_some_and(|f| f.is_function())
                } else {
                    false
                }
            } else {
                false
            };
            if is_iter {
                let Some(items) = crate::webidl::fetch::blob_form::collect_iterable(scope, v) else {
                    return;
                };
                for el in items {
                    let Some(u) = unsigned_long(scope, el, &rd("vibrate")) else {
                        return;
                    };
                    pat.push(u as u32);
                }
            } else {
                let Some(u) = unsigned_long(scope, v, &rd("vibrate")) else {
                    return;
                };
                pat.push(u as u32);
            }
            vibrate_vals = Some(pat);
        }
    }

    let vib_len = vibrate_vals.as_ref().map_or(0, Vec::len);
    if silent && vib_len > 0 {
        fail(
            scope,
            "Silent notifications must not specify vibration patterns.",
            Some(PRE),
        );
        return;
    }
    if renotify && tag.is_empty() {
        fail(
            scope,
            "Notifications which set the renotify flag must specify a non-empty tag.",
            Some(PRE),
        );
        return;
    }
    if actions_len > 0 {
        fail(
            scope,
            "Actions are only supported for persistent notifications shown using ServiceWorkerRegistration.showNotification().",
            Some(PRE),
        );
        return;
    }

    let ts = match timestamp {
        Some(n) => n,
        None => {
            let dk = istr(scope, b"Date");
            global
                .get(scope, dk.into())
                .and_then(as_obj)
                .and_then(|d| call_method(scope, d, "now", &[]))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0)
        }
    };

    let vib_arr = match vibrate_vals {
        Some(xs) => {
            let a = v8::Array::new(scope, xs.len() as i32);
            for (i, &x) in xs.iter().enumerate() {
                a.set_index(scope, i as u32, v8::Number::new(scope, f64::from(x)).into());
            }
            object_freeze(scope, global, a.into())
        }
        None => {
            let a = v8::Array::new(scope, 0);
            object_freeze(scope, global, a.into())
        }
    };
    let empty_actions = v8::Array::new(scope, 0);
    let frozen_actions = object_freeze(scope, global, empty_actions.into());

    let cloned_data: Local<v8::Value> = if data_raw.is_null_or_undefined() {
        v8::null(scope).into()
    } else {
        let sck = istr(scope, b"structuredClone");
        let sc_fn = global.get(scope, sck.into()).and_then(as_fn);
        let cloned = if let Some(f) = sc_fn {
            v8::tc_scope!(let tc, scope);
            match f.call(tc, global.into(), &[data_raw]) {
                Some(v) => Ok(v),
                None => {
                    let exc = tc.exception();
                    tc.reset();
                    let msg = exc
                        .and_then(as_obj)
                        .and_then(|eo| {
                            let mk = istr(tc, b"message");
                            eo.get(tc, mk.into())
                        })
                        .map(|m| m.to_rust_string_lossy(tc))
                        .unwrap_or_else(|| "could not be cloned.".to_string());
                    Err(msg)
                }
            }
        } else {
            Ok(data_raw)
        };
        match cloned {
            Ok(v) => v,
            Err(fallback_msg) => {
                let mut seen = Vec::new();
                let detail = match find_uncloneable(scope, data_raw, 0, &mut seen) {
                    Some(bad) => format!("{bad} could not be cloned."),
                    None => fallback_msg,
                };
                throw_dom_exception(scope, &format!("{PRE}: {detail}"), "DataCloneError");
                return;
            }
        }
    };

    let Some(self_v) = reflect_construct(scope, global, "EventTarget", &[], args.new_target())
    else {
        return;
    };

    let st = v8::Object::new(scope);
    let handlers = v8::Array::new(scope, 4);
    for i in 0..4 {
        handlers.set_index(scope, i, v8::null(scope).into());
    }
    let fields = v8::Array::new(scope, 14);
    fields.set_index(scope, 0, v8::String::new(scope, &title).unwrap().into());
    fields.set_index(scope, 1, v8::String::new(scope, dir).unwrap().into());
    fields.set_index(scope, 2, v8::String::new(scope, &lang).unwrap().into());
    fields.set_index(scope, 3, v8::String::new(scope, &body).unwrap().into());
    fields.set_index(scope, 4, v8::String::new(scope, &tag).unwrap().into());
    fields.set_index(scope, 5, v8::String::new(scope, &icon).unwrap().into());
    fields.set_index(scope, 6, v8::String::new(scope, &badge).unwrap().into());
    fields.set_index(scope, 7, vib_arr);
    fields.set_index(scope, 8, v8::Number::new(scope, ts).into());
    fields.set_index(scope, 9, v8::Boolean::new(scope, renotify).into());
    fields.set_index(scope, 10, v8::Boolean::new(scope, silent).into());
    fields.set_index(
        scope,
        11,
        v8::Boolean::new(scope, require_interaction).into(),
    );
    fields.set_index(scope, 12, cloned_data);
    fields.set_index(scope, 13, frozen_actions);

    let kh = istr(scope, b"h");
    let kf = istr(scope, b"f");
    let kc = istr(scope, b"c");
    let _ = st.set(scope, kh.into(), handlers.into());
    let _ = st.set(scope, kf.into(), fields.into());
    let _ = st.set(scope, kc.into(), v8::Boolean::new(scope, false).into());
    if let Some(self_obj) = as_obj(self_v) {
        priv_set(scope, self_obj, PRIV_NOTIF, st.into());
    }

    let perm = idx_str_lossy(scope, perm_box, 0).unwrap_or_else(|| "default".to_string());
    if perm != "granted" {
        if let Some(fire_fn) = v8::Function::builder_raw(cb_notif_fire_error)
            .data(self_v)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
            let _ = call_method(scope, global, "setTimeout", &[fire_fn.into(), zero]);
        }
    }
    rv.set(self_v);
});

webidl_cb!(fn cb_notif_field_get(scope, args, mut rv) {
    let idx = args.data().uint32_value(scope).unwrap_or(0);
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_NOTIF) else {
        illegal_invocation(scope);
        return;
    };
    let kf = istr(scope, b"f");
    rv_opt(&mut rv, st
        .get(scope, kf.into())
        .and_then(as_arr)
        .and_then(|a| a.get_index(scope, idx)));
});

webidl_cb!(fn cb_notif_close(scope, args) {
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_NOTIF) else {
        illegal_invocation(scope);
        return;
    };
    let kc = istr(scope, b"c");
    let _ = st.set(scope, kc.into(), v8::Boolean::new(scope, true).into());
});

webidl_cb!(fn cb_notif_perm_get(scope, _args, mut rv) {
    let global = scope.get_current_context().global(scope);
    if let Some(perm_box) = priv_get_arr(scope, global, b"diting#s:notif_perm") {
        if let Some(v) = perm_box.get_index(scope, 0) {
            rv.set(v);
            return;
        }
    }
    rv.set(istr(scope, b"default").into());
});

webidl_cb!(fn cb_notif_perm_cb(scope, args) -> Option<()> {
    let pair = as_arr(args.data())?;
    let (Some(cb), Some(res)) = (idx_fn(scope, pair, 0), pair.get_index(scope, 1)) else {
        return None;
    };
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    v8::tc_scope!(let tc, scope);
    let _ = cb.call(tc, undef, &[res]);
});

webidl_cb!(fn cb_notif_req_perm(scope, args, mut rv) {
    let cb = args.get(0);
    if !cb.is_undefined() && !cb.is_function() {
        fail(
            scope,
            "parameter 1 is not of type 'Function'.",
            Some("Failed to execute 'requestPermission' on 'Notification'"),
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(perm_box) = priv_get_arr(scope, global, b"diting#s:notif_perm") else {
        return;
    };
    let cur = idx_str_lossy(scope, perm_box, 0).unwrap_or_else(|| "default".to_string());
    let next_str = if cur == "default" {
        let d: Local<v8::Value> = istr(scope, b"denied").into();
        perm_box.set_index(scope, 0, d);
        "denied"
    } else {
        cur.as_str()
    };
    let res_v: Local<v8::Value> = v8::String::new(scope, next_str).unwrap().into();
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let _ = resolver.resolve(scope, res_v);
    let promise = resolver.get_promise(scope);

    if cb.is_function() {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, cb);
        pair.set_index(scope, 1, res_v);
        if let Some(then_cb) = v8::Function::builder_raw(cb_notif_perm_cb)
            .data(pair.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let _ = promise.then(scope, then_cb);
        }
    }
    rv.set(promise.into());
});

pub fn install_notification_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    // --- Notification ---
    let perm_box = v8::Array::new(scope, 1);
    perm_box.set_index(scope, 0, istr(scope, b"default").into());
    priv_set(scope, global, b"diting#s:notif_perm", perm_box.into());

    if let Some((ctor_obj, proto)) = build_sub_iface(
        scope,
        global,
        "Notification",
        1,
        "EventTarget",
        cb_notif_ctor,
        None,
    ) {
        install_priv_event_handlers(scope, &h, proto, "diting#notif", NOTIF_HANDLERS);
        for (i, &field) in NOTIF_FIELDS.iter().enumerate() {
            let idx_v: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
            if let Some(gf) = make_native_fn(
                scope,
                cb_notif_field_get,
                &format!("get {field}"),
                0,
                Some(idx_v),
            ) {
                let fk: Local<Name> = v8::String::new(scope, field).unwrap().into();
                define_accessor(scope, &h, proto, fk, Some(gf), None, true, true);
            }
        }
        define_method_on(scope, proto, "close", 0, cb_notif_close, None);
        seal_iface(scope, ctor_obj, proto);

        if let Some(gf) = make_native_fn(scope, cb_notif_perm_get, "get permission", 0, None) {
            let pk: Local<Name> = istr(scope, b"permission").into();
            define_accessor(scope, &h, ctor_obj, pk, Some(gf), None, true, true);
        }
        let _cb_d_0: v8::Local<v8::Value> = v8::Integer::new(scope, 2).into();
        if let Some(gf) = make_native_fn(
            scope,
            crate::webidl::core::v8_util::cb_ret_data,
            "get maxActions",
            0,
            Some(_cb_d_0),
        ) {
            let mk: Local<Name> = istr(scope, b"maxActions").into();
            define_accessor(scope, &h, ctor_obj, mk, Some(gf), None, true, true);
        }
        if let Some(rf) = make_native_fn(scope, cb_notif_req_perm, "requestPermission", 0, None) {
            let rk = istr(scope, b"requestPermission");
            let _ =
                ctor_obj.define_own_property(scope, rk.into(), rf.into(), PropertyAttribute::NONE);
        }
    }
}
