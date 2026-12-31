//! Body/Frameset/Window reflecting `on*` event handler properties and
//! `:valid`/`:invalid` form pseudo-class evaluator.
//!
//! Split out of `htmlelem_img_win.rs` along the Image/Audio vs. Window-`on*`
//! responsibility boundary.

use crate::webidl::core::v8_util::{
    as_obj, idx_obj, istr, priv_call, priv_set, prop_arr, prop_bool, prop_obj, prop_set,
    prop_to_str, prop_u32, webidl_cb,
};
use v8::{Local, Name, PropertyDescriptor};

use super::super::htmlelem_core::push_hide_list;
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{RawCb, make_native_fn};
use crate::webidl::svg::svg_values::{svg_dacc, svg_proto};

#[rustfmt::skip]
const BODY_WIN_EVENTS: [&str; 24] = [
    "afterprint", "beforeprint", "beforeunload", "blur", "error", "focus", "gamepadconnected",
    "gamepaddisconnected", "hashchange", "languagechange", "load", "message", "messageerror",
    "offline", "online", "pagehide", "pageshow", "popstate", "rejectionhandled", "resize",
    "scroll", "storage", "unhandledrejection", "unload",
];

fn is_body_or_frameset(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    get_prop(scope, el, "localName")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| matches!(s.to_rust_string_lossy(scope).as_str(), "body" | "frameset"))
}

fn ensure_win_on_store<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    get_prop(scope, global, "__windowOnHandlers")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj)
        .unwrap_or_else(|| {
            let s = v8::Object::new(scope);
            set_prop(scope, global, "__windowOnHandlers", s.into());
            s
        })
}

fn body_window_inline<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Ok(ks) = Local::<v8::String>::try_from(key) {
        let mut buf = [0u8; 64];
        if let Some(key_s) = crate::dom_wrapper::v8_str_ascii_fast(scope, ks, &mut buf)
            && crate::native::event_target::main_body_has_inline_attr(scope, key_s) == Some(false)
        {
            return v8::null(scope).into();
        }
    }
    if let Some(body) = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "body"))
        .and_then(as_obj)
        && is_body_or_frameset(scope, body)
        && let Some(res) = priv_call(
            scope,
            global,
            b"diting#g:resolveInlineHandler",
            &[body.into(), key],
        )
    {
        return res;
    }
    v8::null(scope).into()
}

pub(crate) fn sync_body_frameset_inline_handler(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr_name: &str,
    ks: Local<'_, v8::Value>,
    was_present: bool,
) {
    if !is_body_or_frameset(scope, el) {
        return;
    }
    let is_main = get_prop(scope, global, "document").is_some_and(|md| {
        get_prop(scope, el, "ownerDocument").is_some_and(|od| od.strict_equals(md))
    });
    let ev_name_str = &attr_name[2..];
    let ev_name = v8_str(scope, ev_name_str);
    if !is_main
        || !prop_set(scope, global, "_BODY_WINDOW_EVENT_SET")
            .is_some_and(|set| set.has(scope, ev_name.into()).unwrap_or(false))
    {
        return;
    }
    let store = ensure_win_on_store(scope, global);
    let g = scope.get_current_context().global(scope);
    let handler = if was_present {
        let compiled = priv_call(
            scope,
            global,
            b"diting#g:resolveInlineHandler",
            &[el.into(), ks],
        )
        .filter(|v| v.is_function())
        .unwrap_or_else(|| v8::null(scope).into());
        let _ = store.set(scope, ks, compiled);
        compiled
    } else {
        let _ = store.delete(scope, ks);
        v8::null(scope).into()
    };
    crate::native::event_target::sync_on_handler_listener(scope, g, ev_name_str, handler);
}

webidl_cb!(pub(crate) fn cb_body_win_inline_fn(scope, global, args, mut rv) {
    rv.set(body_window_inline(scope, global, args.get(0)));
});

#[inline]
fn win_on_handler_hit<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key_v: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let key_nm = Local::<Name>::try_from(key_v).ok()?;
    let k = istr(scope, b"__windowOnHandlers");
    if global.has_own_property(scope, k.into()) != Some(true) {
        return None;
    }
    let store = global.get(scope, k.into()).and_then(as_obj)?;
    store
        .has_own_property(scope, key_nm)
        .unwrap_or(false)
        .then(|| store.get(scope, key_v))
        .flatten()
}

webidl_cb!(pub(crate) fn cb_body_win_on_get(scope, global, args, mut rv) {
    let key_v = args.data();
    if !key_v.is_string() { rv.set_null(); return; }
    if let Some(hit) = win_on_handler_hit(scope, global, key_v) { rv.set(hit); return; }
    rv.set(body_window_inline(scope, global, key_v));
});

webidl_cb!(pub(crate) fn cb_plain_win_on_get(scope, global, args, mut rv) {
    let key_v = args.data();
    if key_v.is_string() && let Some(hit) = win_on_handler_hit(scope, global, key_v) {
        rv.set(hit);
    } else {
        rv.set_null();
    }
});

webidl_cb!(pub(crate) fn cb_body_win_on_set(scope, global, args) {
    let key_v = args.data();
    if !key_v.is_string() {
        return;
    }
    let fn_v: Local<v8::Value> = if args.get(0).is_function() {
        crate::native::event_target::stamp_incumbent_on_handler(scope, args.get(0));
        args.get(0)
    } else {
        v8::null(scope).into()
    };
    let store = ensure_win_on_store(scope, global);
    let _ = store.set(scope, key_v, fn_v);
    let prop = key_v.to_rust_string_lossy(scope);
    if let Some(ev_name) = prop.strip_prefix("on") {
        crate::native::event_target::sync_on_handler_listener(scope, global, ev_name, fn_v);
    }
});

webidl_cb!(pub(crate) fn cb_install_win_on_handlers(scope, global, _) -> Option<()> {
    let names_arr = prop_arr(scope, global, "_WINDOW_EVENT_NAMES")?;
    let body_set = prop_set(scope, global, "_BODY_WINDOW_EVENT_SET");
    let get_k = istr(scope, b"get");
    for i in 0..names_arr.length() {
        let Some(nv) = names_arr.get_index(scope, i) else { continue };
        let Some(ns) = nv.to_string(scope) else { continue };
        let key_v = v8_str(scope, &format!("on{}", ns.to_rust_string_lossy(scope)));
        let key_nm: Local<Name> = key_v.into();
        if let Some(cur_d) = global.get_own_property_descriptor(scope, key_nm).and_then(as_obj)
            && !cur_d.has(scope, get_k.into()).unwrap_or(false)
            && get_prop(scope, cur_d, "value").is_some_and(|v| v.is_function())
        {
            continue;
        }
        let is_body_refl = body_set.and_then(|s| s.has(scope, nv)).unwrap_or(false);
        let slot: Local<v8::Value> = key_v.into();
        let g_cb: RawCb = if is_body_refl { cb_body_win_on_get } else { cb_plain_win_on_get };
        let (Some(gfn), Some(sfn)) = (
            make_native_fn(scope, g_cb, "get", 0, Some(slot)),
            make_native_fn(scope, cb_body_win_on_set, "set", 1, Some(slot)),
        ) else {
            continue;
        };
        let mut d = PropertyDescriptor::new_from_get_set(gfn.into(), sfn.into());
        if is_body_refl {
            d.set_enumerable(true);
        }
        d.set_configurable(true);
        let _ = global.define_property(scope, key_nm, &d);
    }
});

pub(super) fn install_body_win_on_handlers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let bw_set = v8::Set::new(scope);
    for ev in BODY_WIN_EVENTS {
        let es = v8_str(scope, ev);
        let _ = bw_set.add(scope, es.into());
    }
    install_hidden_val(scope, global, "_BODY_WINDOW_EVENT_SET", bw_set.into());
    push_hide_list(scope, global, "_BODY_WINDOW_EVENT_SET");
    if let Some(bi_fn) = make_native_fn(scope, cb_body_win_inline_fn, "_bodyWindowInline", 1, None)
    {
        install_hidden_val(scope, global, "_bodyWindowInline", bi_fn.into());
        push_hide_list(scope, global, "_bodyWindowInline");
    }
    if let Some(iw_fn) = make_native_fn(scope, cb_install_win_on_handlers, "", 0, None) {
        priv_set(
            scope,
            global,
            b"diting#g:installWindowOnHandlers",
            iw_fn.into(),
        );
    }
    for iface in ["HTMLBodyElement", "HTMLFrameSetElement"] {
        if let Some((_, body_p)) = svg_proto(scope, global, iface) {
            for ev in BODY_WIN_EVENTS {
                let on_k = format!("on{ev}");
                let slot: Local<v8::Value> = v8_str(scope, &on_k).into();
                svg_dacc(
                    scope,
                    body_p,
                    &on_k,
                    cb_body_win_on_get,
                    Some(cb_body_win_on_set),
                    Some(slot),
                );
            }
        }
    }
}

pub(crate) fn eval_valid_invalid_pseudo(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    want_valid: bool,
) -> Option<bool> {
    let is_valid = |scope: &mut v8::PinScope<'_, '_>, c: Local<'_, v8::Object>| {
        prop_obj(scope, c, "validity")
            .and_then(|vs| get_prop(scope, vs, "valid"))
            .is_some_and(|v| v.boolean_value(scope))
    };
    let ln = prop_to_str(scope, el, "localName").unwrap_or_default();
    if matches!(ln.as_str(), "input" | "select" | "textarea" | "button") {
        return Some(prop_bool(scope, el, "willValidate") && (is_valid(scope, el) == want_valid));
    }
    if matches!(ln.as_str(), "form" | "fieldset") {
        let sel = v8_str(scope, "input, select, textarea, button");
        let mut all_valid = true;
        if let Some(lo) = call_method(scope, el, "querySelectorAll", &[sel.into()]).and_then(as_obj)
        {
            for i in 0..prop_u32(scope, lo, "length").unwrap_or(0) {
                if let Some(c) = idx_obj(scope, lo, i)
                    && prop_bool(scope, c, "willValidate")
                    && !is_valid(scope, c)
                {
                    all_valid = false;
                    break;
                }
            }
        }
        return Some(all_valid == want_valid);
    }
    Some(false)
}
