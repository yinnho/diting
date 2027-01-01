//! Native Rust implementations of core runtime & window shims.
//!
//! Retires 10 top-level JS files:
//! - `secure_context.js` (`globalThis.isSecureContext`)
//! - `lift_slot.js` (`PRIV_LIFT_SLOT` direct Rust `ensure_lift_slot`)
//! - `error_face.js` (Error prototype `.name` normalization + memoized `.stack`)
//! - `swc_urlpattern.js` (`ServiceWorkerContainer` fallback stub)
//! - `networkinformation.js` (`NetworkInformation` interface)
//! - `btoa_atob.js` (spec-exact Latin1 base64 `btoa` / `atob`)
//! - `idle_callbacks.js` (`requestIdleCallback` / `cancelIdleCallback`)
//! - `node_filter.js` (`NodeFilter` constant table)
//! - `raf.js` (`__diting_raf` / `__diting_caf`)
//! - `response_methods.js` (dead fallback superseded by native `fetchapi_api`)

use super::convert::{fail, throw_dom_exception};
use super::value_families::{build_sub_iface, define_method_on, seal_iface};
use crate::webidl::core::v8_helpers::{def_fn_ne, priv_set_fn, rv_opt, set_istr};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{RawCb, define_accessor, make_native_fn};
use crate::webidl::html::htmlelement_api::{get_own_desc, reseat_proto};
use v8::{Local, Name, PropertyAttribute};

pub(crate) const PRIV_LIFT_SLOT: &[u8] = b"diting#lift_slot";
const PRIV_ERR_STACK: &[u8] = b"diting#err_stack";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_is_secure_context, cb_error_stack_get, cb_swc_register, cb_swc_get_regs,
    cb_netinfo_onchange_get, cb_netinfo_onchange_set, cb_netinfo_const_get, cb_btoa, cb_atob,
    cb_ric, cb_ric_fire, cb_ric_time_remaining, cb_cic, cb_raf, cb_caf, cb_raf_frame,
    cb_raf_clear_ts,
);

use super::v8_util::{
    as_arr, as_fn, as_obj, idx_fn, idx_i32, idx_map, idx_obj, istr, priv_get_obj, priv_set,
    webidl_cb,
};

// ---------------------------------------------------------------------------
// 1. isSecureContext (secure_context.js)
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_is_secure_context(scope, global, _, mut rv) {
    let ck = istr(scope, b"__currentUrl");
    let raw_url = global
        .get(scope, ck.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, global.into(), &[]))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let secure = match url::Url::parse(&raw_url) {
        Ok(u) => match u.scheme() {
            "https" | "wss" | "data" | "file" => true,
            "blob" => raw_url
                .strip_prefix("blob:")
                .and_then(|inner| url::Url::parse(inner).ok())
                .map(|iu| iu.scheme() == "https")
                .unwrap_or(false),
            "http" | "ws" => {
                let h = u.host_str().unwrap_or("");
                h == "localhost"
                    || h.ends_with(".localhost")
                    || h == "::1"
                    || h == "[::1]"
                    || h.starts_with("127.")
            }
            _ => false,
        },
        Err(_) => false,
    };
    rv.set_bool(secure);
});

pub fn install_secure_context(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let g = make_native_fn(scope, cb_is_secure_context, "get isSecureContext", 0, None);
    let k: Local<Name> = istr(scope, b"isSecureContext").into();
    define_accessor(scope, &h, global, k, g, None, true, true);
}

// ---------------------------------------------------------------------------
// 2. lift_slot (lift_slot.js)
// ---------------------------------------------------------------------------

/// Return (or lazily create) the null-prototype backing object stored at
/// `PRIV_LIFT_SLOT` on `o` (zero `globalThis` lookup, zero `Object.create` JS call).
pub(crate) fn ensure_lift_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    o: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(s) = priv_get_obj(scope, o, PRIV_LIFT_SLOT) {
        return s;
    }
    let nv: Local<v8::Value> = v8::null(scope).into();
    let s = v8::Object::with_prototype_and_properties(scope, nv, &[], &[]);
    priv_set(scope, o, PRIV_LIFT_SLOT, s.into());
    s
}

// ---------------------------------------------------------------------------
// 3. error_face (error_face.js)
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_error_stack_get(scope, args, mut rv) -> Option<()> {
    let global = scope.get_current_context().global(scope);
    let orig_get = super::v8_util::priv_get_fn(scope, global, b"diting#s:err_stack_get")?;
    let this = args.this();
    let pk_s = istr(scope, PRIV_ERR_STACK);
    let pk = v8::Private::for_api(scope, Some(pk_s));
    if this.has_private(scope, pk) != Some(true) {
        let val = orig_get.call(scope, this.into(), &[])?;
        let _ = this.set_private(scope, pk, val);
        rv.set(val);
        return None;
    }
    rv_opt(&mut rv, this.get_private(scope, pk));
});

pub fn install_error_face(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let pk = istr(scope, b"prototype");
    let nk = istr(scope, b"name");
    for ename in [
        "Error",
        "TypeError",
        "ReferenceError",
        "SyntaxError",
        "RangeError",
        "URIError",
        "EvalError",
    ] {
        let ek = v8::String::new(scope, ename).unwrap();
        let Some(ctor) = global.get(scope, ek.into()).and_then(as_obj) else {
            continue;
        };
        let Some(proto) = ctor.get(scope, pk.into()).and_then(as_obj) else {
            continue;
        };
        let _ =
            proto.define_own_property(scope, nk.into(), ek.into(), PropertyAttribute::DONT_ENUM);
    }

    let ek = istr(scope, b"Error");
    let Some(err_proto) = global
        .get(scope, ek.into())
        .and_then(as_obj)
        .and_then(|c| c.get(scope, pk.into()))
        .and_then(as_obj)
    else {
        return;
    };
    let Some(d) = get_own_desc(scope, &h, err_proto, "stack") else {
        return;
    };
    let gk = istr(scope, b"get");
    let Some(orig_get) = d.get(scope, gk.into()).and_then(as_fn) else {
        return;
    };
    priv_set(scope, global, b"diting#s:err_stack_get", orig_get.into());
    let g = make_native_fn(scope, cb_error_stack_get, "get stack", 0, None);
    let sk: Local<Name> = istr(scope, b"stack").into();
    define_accessor(scope, &h, err_proto, sk, g, None, false, false);
}

// ---------------------------------------------------------------------------
// 4. ServiceWorkerContainer fallback (swc_urlpattern.js)
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_swc_register(scope, mut rv) {
    if let Some(r) = v8::PromiseResolver::new(scope) {
        let u = v8::undefined(scope);
        r.resolve(scope, u.into());
        rv.set(r.get_promise(scope).into());
    }
});

webidl_cb!(fn cb_swc_get_regs(scope, mut rv) {
    if let Some(r) = v8::PromiseResolver::new(scope) {
        let a = v8::Array::new(scope, 0);
        r.resolve(scope, a.into());
        rv.set(r.get_promise(scope).into());
    }
});

pub fn install_swc_stub(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let k = istr(scope, b"ServiceWorkerContainer");
    if global
        .get(scope, k.into())
        .map(|v| !v.is_undefined())
        .unwrap_or(false)
    {
        return;
    }
    let ft = v8::FunctionTemplate::builder_raw(super::v8_util::cb_noop).build(scope);
    ft.set_class_name(k);
    let Some(ctor) = ft.get_function(scope) else {
        return;
    };
    let pk = istr(scope, b"prototype");
    if let Some(proto) = ctor.get(scope, pk.into()).and_then(as_obj) {
        def_fn_ne(scope, proto, "register", 0, cb_swc_register);
        def_fn_ne(scope, proto, "getRegistrations", 0, cb_swc_get_regs);
    }
    global.set(scope, k.into(), ctor.into());
}

// ---------------------------------------------------------------------------
// 5. NetworkInformation (networkinformation.js)
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_netinfo_onchange_get(scope, args, mut rv) {
    let k = istr(scope, b"_onchange");
    let v = args
        .this()
        .get(scope, k.into())
        .filter(|x| !x.is_null_or_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(v);
});

webidl_cb!(fn cb_netinfo_onchange_set(scope, args) {
    let v = args.get(0);
    let val: Local<v8::Value> = if v.is_function() {
        v
    } else {
        v8::null(scope).into()
    };
    let k = istr(scope, b"_onchange");
    args.this().set(scope, k.into(), val);
});

// 0='4g', 1=50, 2=10, 3=false
webidl_cb!(fn cb_netinfo_const_get(scope, args, mut rv) {
    let v: Local<v8::Value> = match args.data().int32_value(scope).unwrap_or(0) {
        0 => istr(scope, b"4g").into(),
        1 => v8::Integer::new(scope, 50).into(),
        2 => v8::Integer::new(scope, 10).into(),
        _ => v8::Boolean::new(scope, false).into(),
    };
    rv.set(v);
});

pub fn install_network_information(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let _cb_d_0: v8::Local<v8::Value> = super::v8_util::istr(scope, b"NetworkInformation").into();
    let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "NetworkInformation",
        0,
        "EventTarget",
        super::v8_util::cb_illegal_ctor_named,
        Some(_cb_d_0),
    ) else {
        return;
    };
    let g = make_native_fn(scope, cb_netinfo_onchange_get, "get onchange", 0, None);
    let s = make_native_fn(scope, cb_netinfo_onchange_set, "set onchange", 1, None);
    let ok: Local<Name> = istr(scope, b"onchange").into();
    define_accessor(scope, &h, proto, ok, g, s, true, true);
    for (name, tag) in [
        ("effectiveType", 0),
        ("rtt", 1),
        ("downlink", 2),
        ("saveData", 3),
    ] {
        let d: Local<v8::Value> = v8::Integer::new(scope, tag).into();
        let gf = make_native_fn(
            scope,
            cb_netinfo_const_get,
            &format!("get {name}"),
            0,
            Some(d),
        );
        let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
        define_accessor(scope, &h, proto, k, gf, None, true, true);
    }
    seal_iface(scope, ctor, proto);
    reseat_proto(
        scope,
        &h,
        proto,
        &[
            "onchange",
            "effectiveType",
            "rtt",
            "downlink",
            "saveData",
            "constructor",
        ],
    );
}

// ---------------------------------------------------------------------------
// 6. btoa / atob (btoa_atob.js)
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_btoa(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Window", "btoa") {
        return None;
    }
    let s = args.get(0).to_string(scope)?;
    let rs = s.to_rust_string_lossy(scope);
    let mut bytes = Vec::with_capacity(rs.len());
    for c in rs.chars() {
        let cp = c as u32;
        if cp > 0xFF {
            throw_dom_exception(
                scope,
                "Failed to execute 'btoa' on 'Window': The string to be encoded contains characters outside of the Latin1 range.",
                "InvalidCharacterError",
            );
            return None;
        }
        bytes.push(cp as u8);
    }
    let encoded = super::b64::encode_std(&bytes);
    rv_opt(&mut rv, v8::String::new_from_one_byte(scope, encoded.as_bytes(), v8::NewStringType::Normal));
});

webidl_cb!(fn cb_atob(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Window", "atob") {
        return None;
    }
    let s = args.get(0).to_string(scope)?;
    let rs = s.to_rust_string_lossy(scope);
    let Some(out) = (rs.is_ascii())
        .then(|| super::b64::decode_forgiving(rs.as_bytes()))
        .flatten()
    else {
        throw_dom_exception(
            scope,
            "Failed to execute 'atob' on 'Window': The string to be decoded is not correctly encoded.",
            "InvalidCharacterError",
        );
        return None;
    };
    rv_opt(&mut rv, v8::String::new_from_one_byte(scope, &out, v8::NewStringType::Normal));
});

pub fn install_btoa_atob(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    for (name, cb) in [("btoa", cb_btoa as RawCb), ("atob", cb_atob as RawCb)] {
        let k = v8::String::new(scope, name).unwrap();
        let exists = global
            .get(scope, k.into())
            .map(|v| !v.is_undefined() && !v.is_null())
            .unwrap_or(false);
        if !exists && let Some(f) = make_native_fn(scope, cb, name, 1, None) {
            global.set(scope, k.into(), f.into());
        }
    }
}

// ---------------------------------------------------------------------------
// 7. requestIdleCallback / cancelIdleCallback (idle_callbacks.js)
// ---------------------------------------------------------------------------

fn date_now(scope: &mut v8::PinScope<'_, '_>) -> f64 {
    let global = scope.get_current_context().global(scope);
    let dk = istr(scope, b"Date");
    let nk = istr(scope, b"now");
    global
        .get(scope, dk.into())
        .and_then(as_obj)
        .and_then(|d| {
            d.get(scope, nk.into())
                .and_then(as_fn)
                .and_then(|f| f.call(scope, d.into(), &[]))
        })
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

webidl_cb!(fn cb_ric_time_remaining(scope, args, mut rv) {
    let start = args.data().number_value(scope).unwrap_or(0.0);
    let rem = (50.0 - (date_now(scope) - start)).max(0.0);
    rv.set_double(rem);
});

webidl_cb!(fn cb_ric_fire(scope, args) -> Option<()> {
    let pair = as_arr(args.data())?;
    let cb = idx_fn(scope, pair, 0)?;
    let start_v = pair
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let deadline = v8::Object::new(scope);
    let dk = istr(scope, b"didTimeout");
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    deadline.set(scope, dk.into(), fv);
    define_method_on(
        scope,
        deadline,
        "timeRemaining",
        0,
        cb_ric_time_remaining,
        Some(start_v),
    );
    let global = scope.get_current_context().global(scope);
    let _ = cb.call(scope, global.into(), &[deadline.into()]);
});

webidl_cb!(fn cb_ric(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Window",
        "requestIdleCallback",
    ) {
        return None;
    }
    let start = date_now(scope);
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, args.get(0));
    let sv: Local<v8::Value> = v8::Number::new(scope, start).into();
    pair.set_index(scope, 1, sv);
    let fire = make_native_fn(scope, cb_ric_fire, "", 0, Some(pair.into()))?;
    let global = scope.get_current_context().global(scope);
    let stk = istr(scope, b"setTimeout");
    if let Some(st) = global.get(scope, stk.into()).and_then(as_fn) {
        let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        rv_opt(&mut rv, st.call(scope, global.into(), &[fire.into(), one]));
    }
});

webidl_cb!(fn cb_cic(scope, args) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Window",
        "cancelIdleCallback",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let ctk = istr(scope, b"clearTimeout");
    if let Some(ct) = global.get(scope, ctk.into()).and_then(as_fn) {
        let _ = ct.call(scope, global.into(), &[args.get(0)]);
    }
});

pub fn install_idle_callbacks(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let rk = istr(scope, b"requestIdleCallback");
    if !global
        .get(scope, rk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
        && let Some(f) = make_native_fn(scope, cb_ric, "requestIdleCallback", 1, None)
    {
        global.set(scope, rk.into(), f.into());
    }
    let ck = istr(scope, b"cancelIdleCallback");
    if !global
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
        && let Some(f) = make_native_fn(scope, cb_cic, "cancelIdleCallback", 1, None)
    {
        global.set(scope, ck.into(), f.into());
    }
}

// ---------------------------------------------------------------------------
// 8. NodeFilter (node_filter.js)
// ---------------------------------------------------------------------------

pub fn install_node_filter(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let nf = v8::Object::new(scope);
    let entries: &[(&str, f64)] = &[
        ("SHOW_ALL", 0xFFFF_FFFFu32 as f64),
        ("SHOW_ELEMENT", 0x1 as f64),
        ("SHOW_ATTRIBUTE", 0x2 as f64),
        ("SHOW_TEXT", 0x4 as f64),
        ("SHOW_CDATA_SECTION", 0x8 as f64),
        ("SHOW_ENTITY_REFERENCE", 0x10 as f64),
        ("SHOW_ENTITY", 0x20 as f64),
        ("SHOW_PROCESSING_INSTRUCTION", 0x40 as f64),
        ("SHOW_COMMENT", 0x80 as f64),
        ("SHOW_DOCUMENT", 0x100 as f64),
        ("SHOW_DOCUMENT_TYPE", 0x200 as f64),
        ("SHOW_DOCUMENT_FRAGMENT", 0x400 as f64),
        ("SHOW_NOTATION", 0x800 as f64),
        ("FILTER_ACCEPT", 1.0),
        ("FILTER_REJECT", 2.0),
        ("FILTER_SKIP", 3.0),
    ];
    for &(name, val) in entries {
        let k = v8::String::new(scope, name).unwrap();
        let v: Local<v8::Value> = v8::Number::new(scope, val).into();
        nf.set(scope, k.into(), v);
    }
    set_istr(scope, global, b"NodeFilter", nf.into());
}

// ---------------------------------------------------------------------------
// 9. __diting_raf / __diting_caf (raf.js)
// ---------------------------------------------------------------------------
// rctx layout: [0]=nextId (i32), [1]=timer (i32), [2]=pending (Map), [3]=frameFn

webidl_cb!(fn cb_raf_clear_ts(scope, global, _) {
    let raf_ts_k = istr(scope, b"diting:raf_ts");
    let raf_ts_sym = v8::Private::for_api(scope, Some(raf_ts_k));
    let undef_v: Local<v8::Value> = v8::undefined(scope).into();
    let _ = global.set_private(scope, raf_ts_sym, undef_v);
});

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// HTML §4.2.4 `<link rel="expect" blocking="render" href="#...">` check:
/// while `document.readyState === "loading"`, any connected `<link rel="expect">`
/// (in the document tree or a connected shadow tree) with `blocking="render"`,
/// matching `media`, and a same-document fragment href blocks rendering until
/// its document-tree target element exists (or parsing finishes for `#`/`#top`).
fn is_document_render_blocked(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    let Some(doc) = super::v8_util::prop_obj(scope, global, "document") else {
        return false;
    };
    if super::v8_util::prop_str(scope, doc, "readyState").as_deref() != Some("loading") {
        return false;
    }
    let candidates: Vec<(String, Option<String>)> =
        crate::dom_direct::with_dom_tree_ref(scope, |h| {
            let dom = &h.0;
            let mut out = Vec::new();
            let mut stack = vec![dom.document()];
            while let Some(id) = stack.pop() {
                if let Some(sr) = dom.shadow_root(id) {
                    stack.push(sr);
                }
                for child in dom.children(id) {
                    stack.push(child);
                }
                let _ = dom.with_node(id, |n| {
                    let Some(name) = n.as_element() else {
                        return;
                    };
                    if name.ns != diting_dom::diting_html5ever::ns!(html)
                        || !str::eq_ignore_ascii_case(&name.local, "link")
                    {
                        return;
                    }
                    let has_expect = n.get_attribute_ns("", "rel").is_some_and(|r| {
                        r.split_ascii_whitespace()
                            .any(|t| t.eq_ignore_ascii_case("expect"))
                    });
                    if !has_expect {
                        return;
                    }
                    let has_render = n.get_attribute_ns("", "blocking").is_some_and(|b| {
                        b.split_ascii_whitespace()
                            .any(|t| t.eq_ignore_ascii_case("render"))
                    });
                    if !has_render {
                        return;
                    }
                    let Some(href) = n.get_attribute_ns("", "href") else {
                        return;
                    };
                    if href.is_empty() {
                        return;
                    }
                    let media = n
                        .get_attribute_ns("", "media")
                        .map(str::trim)
                        .filter(|m| !m.is_empty())
                        .map(str::to_string);
                    out.push((href.to_string(), media));
                });
            }
            out
        })
        .unwrap_or_default();
    if candidates.is_empty() {
        return false;
    }
    let doc_url_str = super::v8_util::prop_str(scope, doc, "URL")
        .filter(|s| !s.is_empty())
        .or_else(|| {
            super::v8_util::prop_obj(scope, global, "location")
                .and_then(|l| super::v8_util::prop_str(scope, l, "href"))
        })
        .unwrap_or_default();
    let base_url_str = super::v8_util::prop_str(scope, doc, "baseURI")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| doc_url_str.clone());
    let Ok(mut doc_no_frag) = url::Url::parse(&doc_url_str) else {
        return false;
    };
    doc_no_frag.set_fragment(None);
    let Ok(base_url) = url::Url::parse(&base_url_str) else {
        return false;
    };
    let mut required_frags: Vec<String> = Vec::new();
    for (href, media) in candidates {
        let Ok(mut resolved) = base_url.join(&href) else {
            continue;
        };
        let Some(frag) = resolved.fragment().map(str::to_string) else {
            continue;
        };
        resolved.set_fragment(None);
        if resolved != doc_no_frag {
            continue;
        }
        if let Some(m) = media {
            v8::tc_scope!(let tc, scope);
            let mv = crate::webidl::fetch::blob_form::v8_str(tc, &m);
            let matches = crate::webidl::fetch::blob_form::call_global(
                tc,
                global,
                "matchMedia",
                &[mv.into()],
            )
            .and_then(as_obj)
            .and_then(|mq| crate::webidl::fetch::blob_form::get_prop(tc, mq, "matches"))
            .is_none_or(|v| v.boolean_value(tc));
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            if !matches {
                continue;
            }
        }
        if frag.is_empty() || frag.eq_ignore_ascii_case("top") {
            return true;
        }
        required_frags.push(frag);
    }
    if required_frags.is_empty() {
        return false;
    }
    crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let dom = &h.0;
        let targets: Vec<(String, String)> = required_frags
            .iter()
            .map(|f| (f.clone(), percent_decode_utf8(f)))
            .collect();
        let mut found = vec![false; targets.len()];
        let mut stack = vec![dom.document()];
        while let Some(id) = stack.pop() {
            for child in dom.children(id) {
                stack.push(child);
            }
            let _ = dom.with_node(id, |n| {
                let Some(name) = n.as_element() else {
                    return;
                };
                let el_id = n.get_attribute_ns("", "id");
                let a_name = if name.ns == diting_dom::diting_html5ever::ns!(html)
                    && str::eq_ignore_ascii_case(&name.local, "a")
                {
                    n.get_attribute_ns("", "name")
                } else {
                    None
                };
                for (idx, (raw, dec)) in targets.iter().enumerate() {
                    if found[idx] {
                        continue;
                    }
                    if el_id.is_some_and(|v| v == raw || v == dec)
                        || a_name.is_some_and(|v| v == raw || v == dec)
                    {
                        found[idx] = true;
                    }
                }
            });
            if found.iter().all(|&f| f) {
                return false;
            }
        }
        found.iter().any(|&f| !f)
    })
    .unwrap_or(false)
}

/// HTML §8.1.7.2 "Update the rendering": flush pending incremental style+layout
/// for up to 4 dirty mounted visible child iframes at the end of an animation frame.
fn flush_dirty_visible_iframes_on_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    const MAX_FLUSH_FRAMES: usize = 4;
    let mut targets = [(0i32, 0i32); MAX_FLUSH_FRAMES];
    let mut count = 0usize;
    if let Some(frames) = crate::webidl::iframe::iframe_registry::top_frames_array(scope, global) {
        let scan_cap = frames.length().min(32);
        for i in 0..scan_cap {
            let Some(el) = idx_obj(scope, frames, i) else {
                continue;
            };
            let Some(el_nid) = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0)
            else {
                continue;
            };
            let Some(doc) = super::v8_util::priv_get_obj(scope, el, b"diting#iframeDoc") else {
                continue;
            };
            let Some(root_nid) = crate::dom_wrapper::iframe_fast_doc_root_nid(scope, doc) else {
                continue;
            };
            targets[count] = (el_nid, root_nid);
            count += 1;
            if count >= MAX_FLUSH_FRAMES {
                break;
            }
        }
    }
    if count == 0
        && let Some(root_nid) = crate::dom_wrapper::single_iframe_root_nid(scope)
        && let Some(doc) = crate::dom_wrapper::iframe_fast_doc_for_root_nid(scope, root_nid)
        && let Some(el) = crate::dom_wrapper::iframe_fast_doc_iframe_el(scope, doc)
        && let Some(el_nid) = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0)
    {
        targets[0] = (el_nid, root_nid);
        count = 1;
    }
    if count == 0 {
        return;
    }
    let _ = crate::layout_host::with_layout_host_ref(scope, |h| {
        for &(el_nid, root_nid) in &targets[..count] {
            h.flush_dirty_iframe_layout(el_nid, root_nid);
        }
    });
}

webidl_cb!(fn cb_raf_frame(scope, _args) -> Option<()> {
    let global = scope.get_current_context().global(scope);
    let rctx = super::v8_util::priv_get_arr(scope, global, b"diting#s:raf_ctx")?;
    let zv: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    rctx.set_index(scope, 1, zv);
    rctx.set_index(scope, 7, v8::Boolean::new(scope, false).into());
    // Fast-skip `<link rel="expect">` render-block check when readyState is
    // already known to be non-"loading" (avoids `document` + `readyState` lookups).
    let maybe_loading = {
        let rs_sym = super::v8_util::priv_key_bytes(scope, b"diting#readyState_val");
        match global
            .get_private(scope, rs_sym)
            .and_then(|v| Local::<v8::String>::try_from(v).ok())
        {
            Some(s) => {
                let mut buf = [0u8; 16];
                crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut buf)
                    .is_none_or(|rs| rs == "loading")
            }
            None => true,
        }
    };
    if maybe_loading && is_document_render_blocked(scope, global) {
        if let Some(pending) = idx_map(scope, rctx, 2)
            && pending.size() > 0
        {
            ensure_raf_scheduled(scope, global);
        }
        return None;
    }
    let ts: Local<v8::Value> =
        if let Some(ms) = crate::webidl::perf::perf_api::fast_event_timestamp_now(scope) {
            v8::Number::new(scope, ms).into()
        } else {
            let pk = istr(scope, b"performance");
            let nk = istr(scope, b"now");
            global
                .get(scope, pk.into())
                .and_then(as_obj)
                .and_then(|p| {
                    p.get(scope, nk.into())
                        .and_then(as_fn)
                        .and_then(|f| f.call(scope, p.into(), &[]))
                })
                .unwrap_or_else(|| v8::Number::new(scope, 0.0).into())
        };
    let frame_ms = f64::from(
        crate::document::raf_frame_ms(scope)
            .unwrap_or(RAF_FRAME_MS)
            .clamp(1, 1000),
    );
    let prev_last = rctx
        .get_index(scope, 5)
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(-1.0);
    let now_val = ts.number_value(scope).unwrap_or(0.0);
    let next_anchor = if prev_last >= 0.0
        && now_val >= prev_last + frame_ms - 2.0
        && now_val < prev_last + frame_ms * 2.0
    {
        prev_last + frame_ms
    } else {
        now_val
    };
    rctx.set_index(scope, 5, v8::Number::new(scope, next_anchor).into());
    rctx.set_index(scope, 6, v8::Boolean::new(scope, true).into());
    let pending = idx_map(scope, rctx, 2)?;
    let pending_size = pending.size();
    let mut single_fn: Option<Local<v8::Function>> = None;
    let mut multi_fns: Vec<Local<v8::Function>> = Vec::new();
    if pending_size == 1 {
        let flat = pending.as_array(scope);
        single_fn = idx_fn(scope, flat, 1);
        pending.clear();
    } else if pending_size > 1 {
        let flat = pending.as_array(scope);
        let count = flat.length() / 2;
        multi_fns.reserve(count as usize);
        for i in 0..count {
            if let Some(f) = idx_fn(scope, flat, i * 2 + 1) {
                multi_fns.push(f);
            }
        }
        pending.clear();
    }
    let raf_ts_sym = super::v8_util::priv_key_bytes(scope, b"diting:raf_ts");
    let _ = global.set_private(scope, raf_ts_sym, ts);
    // Advance live CSS `@keyframes` animation clock before rendering callbacks.
    let keep_css_anim_ticking =
        crate::webidl::anim::anim_lifecycle::sync_live_css_animations_on_frame(scope, global);
    // HTML "Update the rendering": clamp tracked scroll offsets against the
    // latest layout range before running requestAnimationFrame callbacks.
    crate::webidl::dom::domcore_elem_scroll::cross_frame::clamp_tracked_scrollers_on_frame(
        scope, global,
    );
    let mut report_fn_cache: Option<Option<Local<v8::Function>>> = None;
    let mut run_cb = |f: Local<v8::Function>| {
        let exc = {
            let tc = std::pin::pin!(v8::TryCatch::new(scope));
            let mut tc = tc.init();
            let _ = f.call(&tc, global.into(), &[ts]);
            if tc.has_caught() {
                let e = tc.exception();
                diting_runtime::tc_reset_safe!(tc);
                e
            } else {
                None
            }
        };
        if let Some(e) = exc {
            let rf = *report_fn_cache.get_or_insert_with(|| {
                crate::webidl::core::v8_util::priv_get_fn(
                    scope,
                    global,
                    b"diting#g:reportUncaughtError",
                )
            });
            if let Some(rf) = rf {
                let _ = rf.call(scope, global.into(), &[e]);
            }
        }
    };
    if let Some(f) = single_fn {
        run_cb(f);
    } else {
        for f in multi_fns {
            run_cb(f);
        }
    }
    // HTML §6.6.3 "Update the rendering" focus fixup: after this frame's rAF
    // callbacks finish, cascade-check the focused node so a `display: none`
    // transition clears focus before the next frame without breaking same-frame rAFs.
    if let Some(focused_nid) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.0.focused_node())
        .or_else(|| crate::dom_direct::with_dom_tree_ref(scope, |h| h.0.focused_node()))
        .flatten()
    {
        let _ = crate::layout_host::with_layout_host(scope, |h| {
            h.computed_style_prop(focused_nid.index() as i32, "display")
        });
        if crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.0.focused_node())
            .or_else(|| crate::dom_direct::with_dom_tree_ref(scope, |h| h.0.focused_node()))
            .flatten()
            .is_none()
        {
            let nv: Local<v8::Value> = v8::null(scope).into();
            super::v8_util::priv_set(scope, global, b"diting#g:focused", nv);
            super::v8_util::priv_set(scope, global, b"diting#g:tiFocused", nv);
        }
    }
    // W3C Resize Observer §4.2 ("Update the rendering"): deliver resize
    // observations right after requestAnimationFrame callbacks, followed by
    // W3C Intersection Observer §3.2 ("Update intersection observations steps").
    crate::webidl::dom::resize_observer::deliver_resize_observations_on_frame(scope, global);
    crate::webidl::dom::intersection_api::deliver_intersection_observations_on_frame(scope, global);
    // HTML §8.1.7.2 "Update the rendering": flush pending incremental
    // style+layout for dirty mounted visible child iframes at end of frame.
    if crate::dom_wrapper::has_child_iframes(scope) {
        flush_dirty_visible_iframes_on_frame(scope, global);
    }
    if keep_css_anim_ticking {
        let has_user_raf = idx_map(scope, rctx, 2).is_some_and(|m| m.size() > 0);
        ensure_raf_scheduled_inner(scope, global, !has_user_raf);
    }
    rctx.set_index(scope, 6, v8::Boolean::new(scope, false).into());
    if let Some(clear_fn) = idx_fn(scope, rctx, 4) {
        diting_runtime::vm::enqueue_current_microtask(scope, clear_fn);
    } else {
        let undef_v: Local<v8::Value> = v8::undefined(scope).into();
        let _ = global.set_private(scope, raf_ts_sym, undef_v);
    }
});

webidl_cb!(fn cb_raf(scope, args, mut rv) -> Option<()> {
    let global = scope.get_current_context().global(scope);
    let rctx = super::v8_util::priv_get_arr(scope, global, b"diting#s:raf_ctx")?;
    let cb = args.get(0);
    if !cb.is_function() {
        fail(
            scope,
            "The callback provided as parameter 1 is not a function.",
            Some("Failed to execute 'requestAnimationFrame' on 'Window'"),
        );
        return None;
    }
    let next_id = idx_i32(scope, rctx, 0).unwrap_or(0) + 1;
    let id_v: Local<v8::Value> = v8::Integer::new(scope, next_id).into();
    rctx.set_index(scope, 0, id_v);
    if let Some(pending) = idx_map(scope, rctx, 2) {
        let _ = pending.set(scope, id_v, cb);
    }
    ensure_raf_scheduled(scope, global);
    rv.set(id_v);
});

/// Headless rendering frame cadence (8 ms ≈ 120 Hz): preserves strict
/// `rAF -> ResizeObserver -> IntersectionObserver` ordering while letting
/// single-frame observer updates settle ahead of 15 ms macrotask polling.
const RAF_FRAME_MS: i32 = 8;

/// Slower cadence (50 ms ≈ 20 Hz) for continuous CSS-animation-only observer
/// polling when zero user `requestAnimationFrame` callbacks are queued, cutting
/// 120 Hz spinner CPU burn by 6× without affecting user rAF or observer latency.
const CSS_ANIM_OBSERVER_FRAME_MS: i32 = 50;

/// Arm the next rendering frame timer aligned to a periodic vsync boundary
/// (`last_frame_start + RAF_FRAME_MS`) if no frame tick is currently pending.
pub(crate) fn ensure_raf_scheduled(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    ensure_raf_scheduled_inner(scope, global, false);
}

/// Cancel a throttled background rAF timer (1 s / 5 s) and immediately re-arm
/// under the new shallower/foreground budget so lifting a backgrounded tab
/// resumes `requestAnimationFrame` on the next frame instead of stalling until
/// the old 1–5 s timeout expires.
pub(crate) fn reschedule_raf_on_background_lift(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(rctx) = super::v8_util::priv_get_arr(scope, global, b"diting#s:raf_ctx") else {
        return;
    };
    let timer = idx_i32(scope, rctx, 1).unwrap_or(0);
    if timer <= 0 {
        return;
    }
    let prev_css_only = rctx
        .get_index(scope, 7)
        .is_some_and(|v| v.boolean_value(scope));
    let ctk = istr(scope, b"clearTimeout");
    if let Some(ct) = global.get(scope, ctk.into()).and_then(as_fn) {
        let tv: Local<v8::Value> = v8::Integer::new(scope, timer).into();
        let _ = ct.call(scope, global.into(), &[tv]);
    }
    rctx.set_index(scope, 1, v8::Integer::new(scope, 0).into());
    rctx.set_index(scope, 7, v8::Boolean::new(scope, false).into());
    ensure_raf_scheduled_inner(scope, global, prev_css_only);
}

fn ensure_raf_scheduled_inner(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    css_anim_only: bool,
) {
    let Some(rctx) = super::v8_util::priv_get_arr(scope, global, b"diting#s:raf_ctx") else {
        return;
    };
    let mut timer = idx_i32(scope, rctx, 1).unwrap_or(0);
    if timer != 0 {
        let prev_css_only = rctx
            .get_index(scope, 7)
            .is_some_and(|v| v.boolean_value(scope));
        if !css_anim_only && prev_css_only && timer > 0 {
            let ctk = istr(scope, b"clearTimeout");
            if let Some(ct) = global.get(scope, ctk.into()).and_then(as_fn) {
                let tv: Local<v8::Value> = v8::Integer::new(scope, timer).into();
                let _ = ct.call(scope, global.into(), &[tv]);
            }
            rctx.set_index(scope, 1, v8::Integer::new(scope, 0).into());
            rctx.set_index(scope, 7, v8::Boolean::new(scope, false).into());
            timer = 0;
        }
    }
    if timer == 0 {
        let Some(frame_fn) = rctx.get_index(scope, 3) else {
            return;
        };
        let last_ms = rctx
            .get_index(scope, 5)
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite())
            .unwrap_or(-1.0);
        let in_frame = rctx
            .get_index(scope, 6)
            .is_some_and(|v| v.boolean_value(scope));
        let bg_level = crate::webidl::perf::timer_belt::timer_background_level(scope, global);
        let base_frame_ms = crate::document::raf_frame_ms(scope)
            .unwrap_or(RAF_FRAME_MS)
            .clamp(1, 1000);
        let frame_ms = if css_anim_only {
            base_frame_ms.max(CSS_ANIM_OBSERVER_FRAME_MS)
        } else {
            base_frame_ms
        };
        let delay_ms = if bg_level >= 2 {
            // Deep-background idle tab (no command >= 2*background_after):
            // throttle rAF + CSS animation + observer ticks to 0.2 Hz so
            // long-lived idle keepalive sessions do not burn mobile CPU.
            5_000
        } else if bg_level >= 1 {
            // Background idle tab: align rAF to 1 Hz and never bypass
            // `setTimeout` via the immediate `_runAsMacrotask` fast path.
            1_000
        } else if last_ms >= 0.0 {
            let now_ms =
                crate::webidl::dom::intersection_api::observer_cache::perf_now_ms(scope, global);
            if now_ms >= last_ms + f64::from(frame_ms) {
                if !in_frame && !css_anim_only {
                    // Overdue vsync deadline outside an active frame: dispatch on
                    // the immediate macrotask turn ahead of later timers.
                    let mk = istr(scope, b"_runAsMacrotask");
                    if let Some(mt) = global.get(scope, mk.into()).and_then(as_fn) {
                        rctx.set_index(scope, 1, v8::Integer::new(scope, -1).into());
                        rctx.set_index(scope, 7, v8::Boolean::new(scope, false).into());
                        let _ = mt.call(scope, global.into(), &[frame_fn]);
                        return;
                    }
                }
                // Never spin onto `_runAsMacrotask` from inside an executing frame
                // when the frame itself ran longer than frame_ms; yield via
                // setTimeout so pending timers and animation sweeps are not starved.
                frame_ms
            } else {
                let rem = last_ms + f64::from(frame_ms) - now_ms;
                let rounded = if frame_ms >= 16 {
                    rem.floor()
                } else {
                    rem.ceil()
                };
                rounded.clamp(1.0, f64::from(frame_ms)) as i32
            }
        } else {
            frame_ms
        };
        let stk = istr(scope, b"setTimeout");
        if let Some(st) = global.get(scope, stk.into()).and_then(as_fn) {
            let ms: Local<v8::Value> = v8::Integer::new(scope, delay_ms).into();
            if let Some(tid) = st.call(scope, global.into(), &[frame_fn, ms]) {
                rctx.set_index(scope, 1, tid);
                rctx.set_index(scope, 7, v8::Boolean::new(scope, css_anim_only).into());
            }
        }
    }
}

webidl_cb!(fn cb_caf(scope, args) -> Option<()> {
    let global = scope.get_current_context().global(scope);
    let rctx = super::v8_util::priv_get_arr(scope, global, b"diting#s:raf_ctx")?;
    let pending = idx_map(scope, rctx, 2)?;
    let n = args.get(0).number_value(scope).unwrap_or(f64::NAN);
    let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
    let _ = pending.delete(scope, nv);
});

pub fn install_raf(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let rctx = v8::Array::new(scope, 8);
    let zv: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let pending = v8::Map::new(scope);
    rctx.set_index(scope, 0, zv);
    rctx.set_index(scope, 1, zv);
    rctx.set_index(scope, 2, pending.into());
    rctx.set_index(scope, 5, v8::Number::new(scope, -1.0).into());
    rctx.set_index(scope, 6, v8::Boolean::new(scope, false).into());
    rctx.set_index(scope, 7, v8::Boolean::new(scope, false).into());
    priv_set(scope, global, b"diting#s:raf_ctx", rctx.into());
    if let Some(frame_fn) = make_native_fn(scope, cb_raf_frame, "", 0, None) {
        rctx.set_index(scope, 3, frame_fn.into());
    }
    if let Some(clear_fn) = make_native_fn(scope, cb_raf_clear_ts, "", 0, None) {
        rctx.set_index(scope, 4, clear_fn.into());
    }
    priv_set_fn(scope, global, b"diting#g:raf", "raf", 1, cb_raf);
    priv_set_fn(scope, global, b"diting#g:caf", "caf", 1, cb_caf);
}
