//! Native Rust implementations of 4 window/CSS/Location/UA JS files:
//! - `css_static_face.js` (`CSS.supports`, `CSS.escape`, 64 `CSSUnitValue` factories)
//! - `uadata.js` (`NavigatorUAData`)
//! - `location_nav.js` (`__diting_locNavRaw`, `__diting_locNav`, `_locationObj` setters & `assign`/`replace`)
//! - `window_misc.js` (`focus`/`blur`/`print`/`alert`/`confirm`/`prompt`/`open`/`close`/`stop`/`postMessage`)

use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{define_accessor, seat_proto_order};
use crate::webidl::core::convert::throw_type_error as fail;
use crate::webidl::core::v8_helpers::{def_fn_ne, priv_set_fn, rv_opt, set_istr};
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_fn, idx_obj, istr, priv_get_bool, priv_get_set, priv_set_bool,
    webidl_cb,
};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{RawCb, make_native_fn};
use crate::webidl::html::htmlelement_api::get_own_desc;
use v8::{Local, Name, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_css_supports, cb_css_escape, cb_css_unit_factory, cb_uadata_brands, cb_uadata_mobile,
    cb_uadata_platform, cb_uadata_high_entropy, cb_uadata_to_json, cb_loc_nav_raw, cb_loc_nav,
    cb_loc_href_set, cb_loc_assign, cb_loc_replace, cb_loc_part_set, cb_loc_hash_set, cb_win_alert,
    cb_win_confirm, cb_win_prompt, cb_win_open, cb_win_post_message, cb_win_post_message_fire,
    cb_win_stop, cb_win_noop_branded,
);

fn require_win_this(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    this: Local<v8::Object>,
) -> bool {
    if this.strict_equals(global.into()) {
        return true;
    }
    if crate::webidl::core::value_families::is_instance_of_global(
        scope,
        global,
        this.into(),
        "Window",
    ) {
        return true;
    }
    if crate::webidl::iframe::iframe_proxy::is_window_proxy(scope, this) {
        return true;
    }
    if crate::webidl::core::v8_util::prop_bool(scope, this, "_isIframeWin")
        || crate::webidl::core::v8_util::prop_obj(scope, this, "_iframeDoc").is_some()
    {
        return true;
    }
    crate::webidl::core::convert::illegal_invocation(scope);
    false
}

webidl_cb!(fn cb_win_noop_branded(scope, global, args) {
    let _ = require_win_this(scope, global, args.this());
});

webidl_cb!(fn cb_win_stop(scope, global, args) {
    if !require_win_this(scope, global, args.this()) {
        return;
    }
    // Cancel active EventSource instances and dispatch a trusted `error` event (HTML §9.2.2).
    if let Some(live_es) = priv_get_set(scope, global, b"diting#g:liveES") {
        let arr = live_es.as_array(scope);
        for i in 0..arr.length() {
            let Some(es) = idx_obj(scope, arr, i) else {
                continue;
            };
            let close_k = istr(scope, b"close");
            if let Some(close_fn) = es.get(scope, close_k.into()).and_then(as_fn) {
                v8::tc_scope!(let tc, scope);
                let _ = close_fn.call(tc, es.into(), &[]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            let ev_k = istr(scope, b"Event");
            let de_k = istr(scope, b"dispatchEvent");
            if let (Some(ev_ctor), Some(de_fn)) = (
                global.get(scope, ev_k.into()).and_then(as_fn),
                es.get(scope, de_k.into()).and_then(as_fn),
            ) {
                v8::tc_scope!(let tc, scope);
                let err_s = istr(tc, b"error");
                if let Some(ev) = ev_ctor.new_instance(tc, &[err_s.into()]) {
                    let es_fn_k = istr(tc, b"_eventState");
                    if let Some(es_fn) = global.get(tc, es_fn_k.into()).and_then(as_fn) {
                        let kt = istr(tc, b"isTrusted");
                        let bt = v8::Boolean::new(tc, true);
                        let _ = es_fn.call(tc, global.into(), &[ev.into(), kt.into(), bt.into()]);
                    }
                    let _ = de_fn.call(tc, es.into(), &[ev.into()]);
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
    }
    // Invoke any registered stop hooks (e.g. XHR abort-on-stop).
    if let Some(hooks) = priv_get_set(scope, global, b"diting#g:onStop") {
        let arr = hooks.as_array(scope);
        for i in 0..arr.length() {
            if let Some(f) = idx_fn(scope, arr, i) {
                v8::tc_scope!(let tc, scope);
                let _ = f.call(tc, global.into(), &[]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
    }
});

// ---------------------------------------------------------------------------
// 1. css_static_face.js
// ---------------------------------------------------------------------------

#[rustfmt::skip]
const CSS_UNIT_FACTORIES: [&str; 64] = [
    "Hz", "Q", "cap", "ch", "cm", "cqb", "cqh", "cqi", "cqmax", "cqmin", "cqw", "deg", "dpcm",
    "dpi", "dppx", "dvb", "dvh", "dvi", "dvmax", "dvmin", "dvw", "em", "ex", "fr", "grad", "ic",
    "in", "kHz", "lh", "lvb", "lvh", "lvi", "lvmax", "lvmin", "lvw", "mm", "ms", "number", "pc",
    "percent", "pt", "px", "rad", "rcap", "rch", "rem", "rex", "ric", "rlh", "s", "svb", "svh",
    "svi", "svmax", "svmin", "svw", "turn", "vb", "vh", "vi", "vmax", "vmin", "vw", "x",
];

webidl_cb!(fn cb_css_supports(scope, global, args, mut rv) -> Option<()> {
    let res = {
        v8::tc_scope!(let tc, scope);
        let fk = istr(tc, b"op_css_supports");
        let a = args.get(0);
        let b = args.get(1);
        let query = if b.is_string() {
            format!(
                "{}:{}",
                a.to_rust_string_lossy(tc),
                b.to_rust_string_lossy(tc)
            )
        } else {
            a.to_string(tc)
                .map(|s| s.to_rust_string_lossy(tc))
                .unwrap_or_default()
        };
        let qs = v8::String::new(tc, &query)?;
        let val = crate::webidl::core::v8_util::ops_obj(tc, global)
            .and_then(|ops| {
                let f = as_fn(ops.get(tc, fk.into())?)?;
                f.call(tc, ops.into(), &[qs.into()])
            })
            .map(|v| v.boolean_value(tc))
            .unwrap_or(false);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            false
        } else {
            val
        }
    };
    rv.set_bool(res);
});

webidl_cb!(fn cb_css_escape(scope, args, mut rv) -> Option<()> {
    if args.length() < 1 {
        fail(
            scope,
            "Failed to execute 'escape' on 'CSS': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let ss = args.get(0).to_string(scope)?;
    let n = ss.length();
    let mut units = vec![0u16; n];
    if n > 0 {
        ss.write_v2(scope, 0, &mut units, v8::WriteFlags::empty());
    }
    let mut out: Vec<u16> = Vec::with_capacity(n);
    let first_u = units.first().copied();
    let is_only_unit = n == 1;
    for (idx, &u) in units.iter().enumerate() {
        let code = u as u32;
        if code == 0 {
            out.push(0xFFFD);
        } else if (0x0001..=0x001F).contains(&code)
            || code == 0x007F
            || (idx == 0 && (b'0' as u32..=b'9' as u32).contains(&code))
            || (idx == 1
                && first_u == Some(b'-' as u16)
                && (b'0' as u32..=b'9' as u32).contains(&code))
        {
            let esc = format!("\\{code:x} ");
            out.extend(esc.encode_utf16());
        } else if idx == 0 && u == b'-' as u16 && is_only_unit {
            out.push(b'\\' as u16);
            out.push(b'-' as u16);
        } else if code >= 0x0080
            || u == b'-' as u16
            || u == b'_' as u16
            || (u < 0x80 && (u as u8).is_ascii_alphanumeric())
        {
            out.push(u);
        } else {
            out.push(b'\\' as u16);
            out.push(u);
        }
    }
    let Some(res) = v8::String::new_from_two_byte(scope, &out, v8::NewStringType::Normal) else {
        let msg = istr(scope, b"Invalid string length");
        let err = v8::Exception::range_error(scope, msg);
        scope.throw_exception(err);
        return None;
    };
    rv.set(res.into());
});

webidl_cb!(fn cb_css_unit_factory(scope, args, mut rv) -> Option<()> {
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let name = CSS_UNIT_FACTORIES.get(idx).copied().unwrap_or("px");
    if args.length() < 1 {
        fail(
            scope,
            &format!(
                "Failed to execute '{name}' on 'CSS': 1 argument required, but only 0 present."
            ),
        );
        return None;
    }
    let n = args.get(0).number_value(scope)?;
    if !n.is_finite() {
        fail(
            scope,
            &format!(
                "Failed to execute '{name}' on 'CSS': The provided double value is non-finite."
            ),
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let ck = istr(scope, b"CSSUnitValue");
    if let Some(ctor) = global.get(scope, ck.into()).and_then(as_fn) {
        let nv = v8::Number::new(scope, n);
        let unit = v8::String::new(scope, &name.to_ascii_lowercase()).unwrap();
        rv_opt(&mut rv, ctor.new_instance(scope, &[nv.into(), unit.into()]));
    }
});

pub fn install_css_static_face(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let css = v8::Object::new(scope);
    if let Some(sf) = make_native_fn(scope, cb_css_supports, "supports", 2, None) {
        let k = istr(scope, b"supports");
        css.set(scope, k.into(), sf.into());
    }
    if let Some(ef) = make_native_fn(scope, cb_css_escape, "escape", 1, None) {
        let k = istr(scope, b"escape");
        css.set(scope, k.into(), ef.into());
    }
    for (i, &name) in CSS_UNIT_FACTORIES.iter().enumerate() {
        let d = v8::Integer::new(scope, i as i32);
        if let Some(f) = make_native_fn(scope, cb_css_unit_factory, name, 1, Some(d.into())) {
            let k = v8::String::new(scope, name).unwrap();
            let _ = css.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
    }
    set_istr(scope, global, b"CSS", css.into());
}

// ---------------------------------------------------------------------------
// 2. uadata.js (NavigatorUAData)
// ---------------------------------------------------------------------------

fn call_global_0<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let k = v8::String::new(scope, name).unwrap();
    let f = as_fn(global.get(scope, k.into())?)?;
    f.call(scope, global.into(), &[])
}

fn call_global_1<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    name: &str,
    a0: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let k = v8::String::new(scope, name).unwrap();
    let f = as_fn(global.get(scope, k.into())?)?;
    f.call(scope, global.into(), &[a0])
}

webidl_cb!(fn cb_uadata_brands(scope, global, _, mut rv) {
    let maj = call_global_0(scope, global, "__ditingChromeMajorFromUA")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let mv = v8::Number::new(scope, maj);
    rv_opt(&mut rv, call_global_1(scope, global, "__ditingBrandList", mv.into()));
});

fn is_mobile_persona(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) -> bool {
    priv_get_bool(scope, global, b"diting#g:mq_mobile")
        || crate::webidl::perf::dom_ua::ua_is_mobile(
            &crate::webidl::perf::dom_ua::current_ua_string(scope),
        )
}

webidl_cb!(fn cb_uadata_mobile(scope, global, _, mut rv) {
    rv.set_bool(is_mobile_persona(scope, global));
});

webidl_cb!(fn cb_uadata_platform(scope, global, _, mut rv) {
    rv_opt(&mut rv, call_global_0(scope, global, "__ditingUADataPlatformFromUA"));
});

webidl_cb!(fn cb_uadata_high_entropy(scope, global, _, mut rv) {
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let promise = resolver.get_promise(scope);
    let plat = call_global_0(scope, global, "__ditingUADataPlatformFromUA")
        .unwrap_or_else(|| v8::String::empty(scope).into());
    let dev = call_global_0(scope, global, "_getFp").and_then(as_obj);
    let maj_v = call_global_0(scope, global, "__ditingChromeMajorFromUA")
        .unwrap_or_else(|| v8::String::empty(scope).into());
    let maj_str = maj_v.to_rust_string_lossy(scope);
    let maj_num = maj_v.number_value(scope).unwrap_or(0.0);
    let maj_num_v = v8::Number::new(scope, maj_num);
    let fbk = istr(scope, b"__DITING_FULL_BUILD");
    let maj_key = v8::String::new(scope, &maj_str).unwrap();
    let build_v = global
        .get(scope, fbk.into())
        .and_then(as_obj)
        .and_then(|o| o.get(scope, maj_key.into()))
        .filter(|v| v.boolean_value(scope))
        .or_else(|| call_global_1(scope, global, "__ditingNearestBuild", maj_num_v.into()))
        .unwrap_or_else(|| v8::String::empty(scope).into());
    let build_str = build_v.to_rust_string_lossy(scope);
    let brands_for_full =
        call_global_1(scope, global, "__ditingBrandList", maj_num_v.into()).and_then(as_arr);
    let full_arr = if let Some(arr) = brands_for_full {
        let out = v8::Array::new(scope, arr.length() as i32);
        let bk = istr(scope, b"brand");
        let vk = istr(scope, b"version");
        for i in 0..arr.length() {
            if let Some(b) = idx_obj(scope, arr, i) {
                let bname = b
                    .get(scope, bk.into())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let bver = b
                    .get(scope, vk.into())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let full_ver = if bname == "Chromium" || bname == "Google Chrome" {
                    format!("{maj_str}.0.{build_str}")
                } else {
                    format!("{bver}.0.0.0")
                };
                let item = v8::Object::new(scope);
                let bns = v8::String::new(scope, &bname).unwrap();
                let fvs = v8::String::new(scope, &full_ver).unwrap();
                item.set(scope, bk.into(), bns.into());
                item.set(scope, vk.into(), fvs.into());
                out.set_index(scope, i, item.into());
            }
        }
        out
    } else {
        v8::Array::new(scope, 0)
    };
    let brands = call_global_1(scope, global, "__ditingBrandList", maj_num_v.into())
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    fn dev_field<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        dev: Option<Local<'s, v8::Object>>,
        k: &str,
    ) -> Local<'s, v8::Value> {
        dev.and_then(|d| {
            let ks = v8::String::new(sc, k).unwrap();
            d.get(sc, ks.into())
        })
        .unwrap_or_else(|| v8::undefined(sc).into())
    }
    let res = v8::Object::new(scope);
    let mobile = is_mobile_persona(scope, global);
    let ua = crate::webidl::perf::dom_ua::current_ua_string(scope);
    let is_android = ua.contains("Android");
    let arch: Local<v8::Value> = if mobile && is_android {
        v8::String::empty(scope).into()
    } else {
        dev_field(scope, dev, "arch")
    };
    let bitness: Local<v8::Value> = if mobile && is_android {
        v8::String::empty(scope).into()
    } else {
        dev_field(scope, dev, "bitness")
    };
    let pv: Local<v8::Value> = if is_android {
        crate::webidl::perf::dom_ua::ua_android_version(&ua)
            .and_then(|v| v8::String::new(scope, &v).map(Into::into))
            .unwrap_or_else(|| dev_field(scope, dev, "platformVersion"))
    } else if ua.contains("iPhone") || ua.contains("iPad") {
        crate::webidl::perf::dom_ua::ua_ios_version(&ua)
            .and_then(|v| v8::String::new(scope, &v).map(Into::into))
            .unwrap_or_else(|| dev_field(scope, dev, "platformVersion"))
    } else {
        dev_field(scope, dev, "platformVersion")
    };
    let ufv = v8::String::new(scope, &format!("{maj_str}.0.{build_str}")).unwrap();
    let model_str = if mobile && is_android {
        crate::webidl::perf::dom_ua::ua_android_model(&ua).unwrap_or_default()
    } else {
        String::new()
    };
    let model_v = v8::String::new(scope, &model_str).unwrap();
    let mob_v = v8::Boolean::new(scope, mobile);
    let fv = v8::Boolean::new(scope, false);
    let ff_label = if mobile {
        istr(scope, b"Mobile")
    } else {
        istr(scope, b"Desktop")
    };
    let ff_arr = v8::Array::new_with_elements(scope, &[ff_label.into()]);
    for (k, v) in [
        ("architecture", arch),
        ("bitness", bitness),
        ("brands", brands),
        ("formFactors", ff_arr.into()),
        ("fullVersionList", full_arr.into()),
        ("mobile", mob_v.into()),
        ("model", model_v.into()),
        ("platform", plat),
        ("platformVersion", pv),
        ("uaFullVersion", ufv.into()),
        ("wow64", fv.into()),
    ] {
        let ks = v8::String::new(scope, k).unwrap();
        res.set(scope, ks.into(), v);
    }
    resolver.resolve(scope, res.into());
    rv.set(promise.into());
});

webidl_cb!(fn cb_uadata_to_json(scope, args, mut rv) {
    let this = args.this();
    let out = v8::Object::new(scope);
    for k in ["brands", "mobile", "platform"] {
        let ks = v8::String::new(scope, k).unwrap();
        let v = this
            .get(scope, ks.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        out.set(scope, ks.into(), v);
    }
    rv.set(out.into());
});

pub fn install_uadata(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let _cb_d_0: v8::Local<v8::Value> =
        crate::webidl::core::v8_util::istr(scope, b"NavigatorUAData").into();
    let Some(ctor) = make_ctor(
        scope,
        crate::webidl::core::v8_util::cb_illegal_ctor_named,
        "NavigatorUAData",
        0,
        Some(_cb_d_0),
    ) else {
        return;
    };
    let pk = istr(scope, b"prototype");
    if let Some(proto) = ctor.get(scope, pk.into()).and_then(as_obj) {
        for (name, cb) in [
            ("brands", cb_uadata_brands as RawCb),
            ("mobile", cb_uadata_mobile as RawCb),
            ("platform", cb_uadata_platform as RawCb),
        ] {
            if let Some(g) = make_native_fn(scope, cb, &format!("get {name}"), 0, None) {
                let nk: Local<Name> = v8::String::new(scope, name).unwrap().into();
                define_accessor(scope, proto, nk, Some(g), None);
            }
        }
        if let Some(f) = make_native_fn(
            scope,
            cb_uadata_high_entropy,
            "getHighEntropyValues",
            1,
            None,
        ) {
            let k = istr(scope, b"getHighEntropyValues");
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
        def_fn_ne(scope, proto, "toJSON", 0, cb_uadata_to_json);
        seat_proto_order(
            scope,
            proto,
            &[
                "brands",
                "mobile",
                "platform",
                "getHighEntropyValues",
                "toJSON",
                "constructor",
            ],
        );
    }
    set_istr(scope, global, b"NavigatorUAData", ctor.into());
}

// ---------------------------------------------------------------------------
// 3. location_nav.js
// ---------------------------------------------------------------------------

fn scroll_doc_to_top(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    doc: Local<v8::Object>,
) {
    let win = doc
        .get(scope, istr(scope, b"defaultView").into())
        .and_then(as_obj)
        .unwrap_or(global);
    let st_k = istr(scope, b"scrollTo");
    if let Some(stf) = win.get(scope, st_k.into()).and_then(as_fn) {
        let opts = v8::Object::new(scope);
        let z = v8::Number::new(scope, 0.0);
        let auto_s = istr(scope, b"auto");
        let lk = istr(scope, b"left");
        let tk = istr(scope, b"top");
        let bk = istr(scope, b"behavior");
        opts.set(scope, lk.into(), z.into());
        opts.set(scope, tk.into(), z.into());
        opts.set(scope, bk.into(), auto_s.into());
        let _ = stf.call(scope, win.into(), &[opts.into()]);
    }
}

/// Pure-Rust `decodeURIComponent` for fragment strings: returns `Cow::Borrowed`
/// with zero allocations when `raw` has no `'%'`, decodes valid UTF-8 percent
/// escapes cleanly, and falls back to `Cow::Borrowed(raw)` on malformed `%`
/// sequences or invalid UTF-8 (matching `try { decodeURIComponent(raw) } catch { raw }`).
fn decode_fragment_fast(raw: &str) -> std::borrow::Cow<'_, str> {
    if !raw.as_bytes().contains(&b'%') {
        return std::borrow::Cow::Borrowed(raw);
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return std::borrow::Cow::Borrowed(raw);
            }
            let hex = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            };
            let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) else {
                return std::borrow::Cow::Borrowed(raw);
            };
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    match String::from_utf8(out) {
        Ok(s) => std::borrow::Cow::Owned(s),
        Err(_) => std::borrow::Cow::Borrowed(raw),
    }
}

/// HTML §7.4.6.2 "scroll to the fragment" for any document (top-level or iframe).
/// When `scroll_top_if_empty` is true (e.g., history traversal back to a URL
/// without `#frag`), scrolls the document's viewport to `(0, 0)` with
/// `behavior: "auto"` (honoring `scroll-behavior: smooth`).
pub(crate) fn loc_scroll_to_fragment_on(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    doc: Local<v8::Object>,
    href: &str,
    scroll_top_if_empty: bool,
) {
    let raw_frag_opt = href.split_once('#').map(|(_, f)| f);
    let Some(raw_frag) = raw_frag_opt else {
        if !scroll_top_if_empty {
            return;
        }
        v8::tc_scope!(let tc, scope);
        scroll_doc_to_top(tc, global, doc);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        return;
    };
    if raw_frag.is_empty() {
        v8::tc_scope!(let tc, scope);
        scroll_doc_to_top(tc, global, doc);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        return;
    }
    let decoded = decode_fragment_fast(raw_frag);
    if let Some(fast_res) = crate::webidl::dom::live_collections_html::find_fragment_target_nid_fast(
        scope, doc, &decoded,
    ) {
        match fast_res {
            Ok(target_nid) => {
                v8::tc_scope!(let tc, scope);
                let target_v =
                    crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(tc, global, target_nid);
                if let Some(e) = as_obj(target_v) {
                    let siv = istr(tc, b"scrollIntoView");
                    if let Some(sf) = e.get(tc, siv.into()).and_then(as_fn) {
                        let _ = sf.call(tc, e.into(), &[]);
                    }
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            Err(()) => {
                if raw_frag.eq_ignore_ascii_case("top") {
                    v8::tc_scope!(let tc, scope);
                    scroll_doc_to_top(tc, global, doc);
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                    }
                }
            }
        }
        return;
    }
    v8::tc_scope!(let tc, scope);
    let frag = {
        let dck = istr(tc, b"decodeURIComponent");
        let rs = v8::String::new(tc, raw_frag).unwrap();
        let dec = global
            .get(tc, dck.into())
            .and_then(as_fn)
            .and_then(|f| f.call(tc, global.into(), &[rs.into()]));
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            rs
        } else {
            dec.and_then(|v| v.to_string(tc)).unwrap_or(rs)
        }
    };
    let gebi = istr(tc, b"getElementById");
    let gebn = istr(tc, b"getElementsByName");
    let el = doc
        .get(tc, gebi.into())
        .and_then(as_fn)
        .and_then(|f| f.call(tc, doc.into(), &[frag.into()]))
        .and_then(as_obj)
        .or_else(|| {
            let list = doc
                .get(tc, gebn.into())
                .and_then(as_fn)
                .and_then(|f| f.call(tc, doc.into(), &[frag.into()]))
                .and_then(as_obj)?;
            let len = list
                .get(tc, istr(tc, b"length").into())
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0)
                .min(256);
            let mut first_any = None;
            let lnk = istr(tc, b"localName");
            for i in 0..len {
                if let Some(item) = list.get_index(tc, i).and_then(as_obj) {
                    if first_any.is_none() {
                        first_any = Some(item);
                    }
                    if item
                        .get(tc, lnk.into())
                        .map(|v| v.to_rust_string_lossy(tc))
                        .as_deref()
                        == Some("a")
                    {
                        return Some(item);
                    }
                }
            }
            first_any
        });
    if let Some(e) = el {
        let siv = istr(tc, b"scrollIntoView");
        if let Some(sf) = e.get(tc, siv.into()).and_then(as_fn) {
            let _ = sf.call(tc, e.into(), &[]);
        }
    } else if raw_frag.eq_ignore_ascii_case("top") {
        scroll_doc_to_top(tc, global, doc);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

fn loc_scroll_to_fragment(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>, href: &str) {
    let dk = istr(scope, b"document");
    if let Some(doc) = global.get(scope, dk.into()).and_then(as_obj) {
        loc_scroll_to_fragment_on(scope, global, doc, href, false);
    }
}

fn loc_go_raw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    url_val: Local<v8::Value>,
    replace: bool,
    from_click: bool,
) {
    let Some(us) = url_val.to_string(scope) else {
        return;
    };
    let raw_s = us.to_rust_string_lossy(scope);
    let cur = call_global_0(scope, global, "__currentUrl")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !from_click {
        let parsed_ok = {
            v8::tc_scope!(let tc, scope);
            let uk = istr(tc, b"URL");
            let u_ctor = global.get(tc, uk.into()).and_then(as_fn);
            let ok = if let Some(uc) = u_ctor {
                let res = if !cur.is_empty() && cur.contains(':') {
                    let cur_v = v8::String::new(tc, &cur).unwrap();
                    uc.new_instance(tc, &[us.into(), cur_v.into()])
                } else {
                    uc.new_instance(tc, &[us.into()])
                };
                res.is_some() && !tc.has_caught()
            } else {
                true
            };
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            ok
        };
        if !parsed_ok {
            let err = crate::webidl::core::convert::new_dom_exception(
                scope,
                &format!("Failed to navigate 'Location': '{raw_s}' is not a valid URL."),
                "SyntaxError",
            );
            scope.throw_exception(err);
            return;
        }
    }
    let r_val = call_global_1(scope, global, "_resolveUrl", us.into()).unwrap_or(us.into());
    let r = r_val.to_rust_string_lossy(scope);
    let r_base = r.split('#').next().unwrap_or("");
    let cur_base = cur.split('#').next().unwrap_or("");
    if r.contains('#') && r_base == cur_base {
        let normalized = url::Url::parse(&r)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| r.clone());
        if normalized != cur {
            let ready_complete = {
                let dk = istr(scope, b"document");
                let rk = istr(scope, b"readyState");
                global
                    .get(scope, dk.into())
                    .and_then(as_obj)
                    .and_then(|d| d.get(scope, rk.into()))
                    .map(|v| v.to_rust_string_lossy(scope) == "complete")
                    .unwrap_or(true)
            };
            let effective_replace = replace || !ready_complete;
            let hk = istr(scope, b"history");
            let mut pop_state: Local<v8::Value> = v8::null(scope).into();
            if let Some(hist) = global.get(scope, hk.into()).and_then(as_obj) {
                let empty = v8::String::empty(scope);
                let ns = v8::String::new(scope, &normalized).unwrap();
                if effective_replace {
                    let sk = istr(scope, b"state");
                    let st = hist
                        .get(scope, sk.into())
                        .unwrap_or_else(|| v8::null(scope).into());
                    pop_state = st;
                    let rk = istr(scope, b"replaceState");
                    if let Some(rf) = hist.get(scope, rk.into()).and_then(as_fn) {
                        let _ = rf.call(scope, hist.into(), &[st, empty.into(), ns.into()]);
                    }
                } else {
                    let pk = istr(scope, b"pushState");
                    if let Some(pf) = hist.get(scope, pk.into()).and_then(as_fn) {
                        let nv = v8::null(scope);
                        let _ = pf.call(scope, hist.into(), &[nv.into(), empty.into(), ns.into()]);
                    }
                }
            }
            crate::webidl::perf::history_mo::hist_fire_popstate(scope, global, pop_state);
            crate::webidl::perf::history_mo::hist_queue_hashchange(
                scope,
                global,
                &cur,
                &normalized,
            );
        }
        loc_scroll_to_fragment(scope, global, &normalized);
        return;
    }
    let vk = istr(scope, b"__virtualUrl");
    let rs = v8::String::new(scope, &r).unwrap();
    global.set(scope, vk.into(), rs.into());
    let ops = crate::webidl::core::v8_util::ops_obj(scope, global);
    if !from_click && let Some(ops) = ops {
        v8::tc_scope!(let tc, scope);
        let ck = istr(tc, b"op_console_msg");
        if let Some(cf) = ops.get(tc, ck.into()).and_then(as_fn) {
            let payload = v8::Object::new(tc);
            let mk = istr(tc, b"method");
            let pk = istr(tc, b"params");
            let mv = istr(tc, b"Page.frameRequestedNavigation");
            let params = v8::Object::new(tc);
            let rsk = istr(tc, b"reason");
            let uk = istr(tc, b"url");
            let dk = istr(tc, b"disposition");
            let rsv = istr(tc, b"scriptInitiated");
            let dv = istr(tc, b"currentTab");
            if let Some(r_js) = v8::String::new(tc, &r) {
                params.set(tc, rsk.into(), rsv.into());
                params.set(tc, uk.into(), r_js.into());
                params.set(tc, dk.into(), dv.into());
                payload.set(tc, mk.into(), mv.into());
                payload.set(tc, pk.into(), params.into());
                if let Some(j) = v8::json::stringify(tc, payload.into()) {
                    let msg = format!("\0__diting_cdp_ev__:{}", j.to_rust_string_lossy(tc));
                    if let Some(ms) = v8::String::new(tc, &msg) {
                        let dbg = istr(tc, b"debug");
                        let _ = cf.call(tc, ops.into(), &[dbg.into(), ms.into()]);
                    }
                }
            }
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    priv_set_bool(scope, global, b"diting#g:nav_replace", replace);
    let next_seq = crate::webidl::core::v8_util::priv_get_i32(scope, global, b"diting#g:nav_seq")
        .unwrap_or(0)
        .wrapping_add(1);
    crate::webidl::core::v8_util::priv_set_i32(scope, global, b"diting#g:nav_seq", next_seq);
    if let Some(ops) = ops {
        let nk = istr(scope, b"op_navigate");
        if let Some(nf) = ops.get(scope, nk.into()).and_then(as_fn) {
            let get_s = istr(scope, b"GET");
            let empty = v8::String::empty(scope);
            let _ = nf.call(scope, ops.into(), &[rs.into(), get_s.into(), empty.into()]);
        }
    }
}

fn loc_go(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    url_val: Local<v8::Value>,
    replace: bool,
    from_click: bool,
) {
    let ik = istr(scope, b"__navigationIntercept");
    if let Some(inf) = global.get(scope, ik.into()).and_then(as_fn) {
        let Some(us) = url_val.to_string(scope) else {
            return;
        };
        let resolved = call_global_1(scope, global, "_resolveUrl", us.into()).unwrap_or(us.into());
        let rep_v = v8::Boolean::new(scope, replace);
        if inf
            .call(scope, global.into(), &[resolved, rep_v.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            return;
        }
    }
    loc_go_raw(scope, global, url_val, replace, from_click);
}

webidl_cb!(fn cb_loc_nav_raw(scope, global, args) {
    let rep = args.get(1).boolean_value(scope);
    let fc = args.get(2).boolean_value(scope);
    loc_go_raw(scope, global, args.get(0), rep, fc);
});

webidl_cb!(fn cb_loc_nav(scope, global, args) {
    let rep = args.get(1).boolean_value(scope);
    let fc = args.get(2).boolean_value(scope);
    loc_go(scope, global, args.get(0), rep, fc);
});

fn dispatch_loc_nav(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    url_val: Local<v8::Value>,
    replace: bool,
    from_click: bool,
) {
    let rv = v8::Boolean::new(scope, replace);
    let fv = v8::Boolean::new(scope, from_click);
    if crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:locNav",
        &[url_val, rv.into(), fv.into()],
    )
    .is_none()
    {
        loc_go(scope, global, url_val, replace, from_click);
    }
}

webidl_cb!(fn cb_loc_href_set(scope, global, args) {
    dispatch_loc_nav(scope, global, args.get(0), false, false);
});

webidl_cb!(fn cb_loc_assign(scope, args) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Location", "assign") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    dispatch_loc_nav(scope, global, args.get(0), false, false);
});

webidl_cb!(fn cb_loc_replace(scope, args) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Location", "replace") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    dispatch_loc_nav(scope, global, args.get(0), true, false);
});

const LOC_PARTS: [&str; 6] = ["protocol", "host", "hostname", "port", "pathname", "search"];

pub(crate) fn is_valid_url_scheme_input(raw: &str) -> bool {
    let scheme = raw.split(':').next().unwrap_or("");
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

webidl_cb!(fn cb_loc_part_set(scope, args) -> Option<()> {
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let &part = LOC_PARTS.get(idx)?;
    if part == "protocol" {
        let vs = args.get(0).to_string(scope)?;
        let raw = vs.to_rust_string_lossy(scope);
        if !is_valid_url_scheme_input(&raw) {
            crate::webidl::core::convert::throw_dom_exception(
                scope,
                "Failed to set the 'protocol' property on 'Location': The scheme of the URL is invalid.",
                "SyntaxError",
            );
            return None;
        }
    }
    let global = scope.get_current_context().global(scope);
    let href_opt = {
        v8::tc_scope!(let tc, scope);
        let uk = istr(tc, b"URL");
        let cur = call_global_0(tc, global, "__currentUrl");
        let sv = args.get(0).to_string(tc);
        let res = (|| {
            let uc = as_fn(global.get(tc, uk.into())?)?;
            let u = uc.new_instance(tc, &[cur?])?;
            let pk = v8::String::new(tc, part).unwrap();
            u.set(tc, pk.into(), sv?.into());
            let hk = istr(tc, b"href");
            u.get(tc, hk.into()).map(|v| v.to_rust_string_lossy(tc))
        })();
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            None
        } else {
            res
        }
    };
    if let Some(href) = href_opt {
        let hs = v8::String::new(scope, &href).unwrap();
        loc_go(scope, global, hs.into(), false, false);
    }
});

webidl_cb!(fn cb_loc_hash_set(scope, args) -> Option<()> {
    let vs = args.get(0).to_string(scope)?;
    let raw = vs.to_rust_string_lossy(scope);
    let stripped = raw.strip_prefix('#').unwrap_or(&raw);
    let global = scope.get_current_context().global(scope);
    let href_opt = {
        v8::tc_scope!(let tc, scope);
        let uk = istr(tc, b"URL");
        let cur = call_global_0(tc, global, "__currentUrl");
        let hash_arg = v8::String::new(tc, &format!("#{stripped}")).unwrap();
        let res = (|| {
            let uc = as_fn(global.get(tc, uk.into())?)?;
            let u = uc.new_instance(tc, &[hash_arg.into(), cur?])?;
            let hk = istr(tc, b"href");
            u.get(tc, hk.into()).map(|v| v.to_rust_string_lossy(tc))
        })();
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            None
        } else {
            res
        }
    };
    if let Some(href) = href_opt {
        let hs = v8::String::new(scope, &href).unwrap();
        loc_go(scope, global, hs.into(), false, false);
    }
});

pub fn install_location_nav(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    priv_set_fn(
        scope,
        global,
        b"diting#g:locNavRaw",
        "locNavRaw",
        3,
        cb_loc_nav_raw,
    );
    priv_set_fn(scope, global, b"diting#g:locNav", "locNav", 3, cb_loc_nav);
    let lk = istr(scope, b"_locationObj");
    let Some(loc) = global.get(scope, lk.into()).and_then(as_obj) else {
        return;
    };
    let Some(helpers) = obj_helpers(scope, global) else {
        return;
    };
    fn existing_get<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        helpers: &crate::webidl::finalize::finalize_core::ObjHelpers<'_>,
        loc: Local<'_, v8::Object>,
        name: &str,
    ) -> Option<Local<'s, v8::Function>> {
        let gk = istr(sc, b"get");
        get_own_desc(sc, helpers, loc, name)
            .and_then(|d| d.get(sc, gk.into()))
            .and_then(as_fn)
    }
    let href_get = existing_get(scope, &helpers, loc, "href");
    if let Some(hs) = make_native_fn(scope, cb_loc_href_set, "set href", 1, None) {
        let k: Local<Name> = istr(scope, b"href").into();
        define_accessor(scope, loc, k, href_get, Some(hs));
    }
    if let Some(af) = make_native_fn(scope, cb_loc_assign, "assign", 1, None) {
        let k = istr(scope, b"assign");
        loc.set(scope, k.into(), af.into());
    }
    if let Some(rf) = make_native_fn(scope, cb_loc_replace, "replace", 1, None) {
        set_istr(scope, loc, b"replace", rf.into());
    }
    for (i, &name) in LOC_PARTS.iter().enumerate() {
        let g = existing_get(scope, &helpers, loc, name);
        let d = v8::Integer::new(scope, i as i32);
        if let Some(s) = make_native_fn(
            scope,
            cb_loc_part_set,
            &format!("set {name}"),
            1,
            Some(d.into()),
        ) {
            let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
            define_accessor(scope, loc, k, g, Some(s));
        }
    }
    let hash_get = existing_get(scope, &helpers, loc, "hash");
    if let Some(hs) = make_native_fn(scope, cb_loc_hash_set, "set hash", 1, None) {
        let k: Local<Name> = istr(scope, b"hash").into();
        define_accessor(scope, loc, k, hash_get, Some(hs));
    }
}

// ---------------------------------------------------------------------------
// 4. window_misc.js
// ---------------------------------------------------------------------------

fn call_dialog<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    kind: &str,
    msg: Local<v8::Value>,
    default_prompt: Local<v8::Value>,
) -> (bool, Option<Local<'s, v8::Value>>) {
    let default_str = if default_prompt.is_undefined() {
        String::new()
    } else {
        default_prompt
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    let arg_str = if msg.is_undefined() {
        "undefined".to_string()
    } else if msg.is_null() {
        "null".to_string()
    } else {
        msg.to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    let fk = istr(scope, b"op_dialog");
    v8::tc_scope!(let tc, scope);
    let parsed = (|| {
        let ops = crate::webidl::core::v8_util::ops_obj(tc, global)?;
        let f = as_fn(ops.get(tc, fk.into())?)?;
        let ks = v8::String::new(tc, kind).unwrap();
        let ms = v8::String::new(tc, &arg_str).unwrap();
        let ds = v8::String::new(tc, &default_str).unwrap();
        let raw = f.call(tc, ops.into(), &[ks.into(), ms.into(), ds.into()])?;
        crate::webidl::core::v8_util::as_obj_or_parse_json(tc, raw)
    })();
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return (false, None);
    }
    if let Some(o) = parsed {
        let ak = istr(tc, b"accept");
        let vk = istr(tc, b"value");
        let accept = o
            .get(tc, ak.into())
            .map(|v| v.boolean_value(tc))
            .unwrap_or(false);
        let val = o.get(tc, vk.into()).filter(|v| !v.is_null_or_undefined());
        (accept, val)
    } else {
        (false, None)
    }
}

webidl_cb!(fn cb_win_alert(scope, global, args) {
    if !require_win_this(scope, global, args.this()) {
        return;
    }
    let _ = call_dialog(scope, global, "alert", args.get(0), args.get(1));
});

webidl_cb!(fn cb_win_confirm(scope, global, args, mut rv) {
    if !require_win_this(scope, global, args.this()) {
        return;
    }
    let (accept, _) = call_dialog(scope, global, "confirm", args.get(0), args.get(1));
    rv.set_bool(accept);
});

webidl_cb!(fn cb_win_prompt(scope, global, args, mut rv) {
    if !require_win_this(scope, global, args.this()) {
        return;
    }
    let (accept, val) = call_dialog(scope, global, "prompt", args.get(0), args.get(1));
if !accept {
        rv.set_null();
        return;
    }
    if let Some(v) = val {
        rv.set(v);
        return;
    }
    let def = args.get(1);
    if def.is_null_or_undefined() {
        rv.set(v8::String::empty(scope).into());
    } else if let Some(s) = def.to_string(scope) {
        rv.set(s.into());
    }
});

webidl_cb!(fn cb_win_open(scope, global, args, mut rv) {
    if !require_win_this(scope, global, args.this()) {
        return;
    }
    let raw_url = if args.get(0).is_null_or_undefined() {
        String::new()
    } else {
        args.get(0)
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    let resolved = if !raw_url.is_empty() {
        let lk = istr(scope, b"location");
        let hk = istr(scope, b"href");
        let base = global
            .get(scope, lk.into())
            .and_then(as_obj)
            .and_then(|l| l.get(scope, hk.into()))
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "about:blank".to_string());
        match crate::webidl::core::url_core::resolve_url(&raw_url, &base) {
            Some(resolved_href) => resolved_href,
            None => {
                let msg = format!(
                    "Failed to execute 'open' on 'Window': Unable to open a window with invalid URL '{raw_url}'."
                );
                let exc = crate::webidl::core::convert::new_dom_exception(
                    scope,
                    &msg,
                    "SyntaxError",
                );
                scope.throw_exception(exc);
                return;
            }
        }
    } else {
        raw_url
    };
    let target = if args.get(1).is_null_or_undefined() {
        String::new()
    } else {
        args.get(1)
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    let features = if args.get(2).is_null_or_undefined() {
        String::new()
    } else {
        args.get(2)
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    {
        v8::tc_scope!(let tc, scope);
        let ck = istr(tc, b"op_console_msg");
        if let Some(ops) = crate::webidl::core::v8_util::ops_obj(tc, global)
            && let Some(cf) = ops.get(tc, ck.into()).and_then(as_fn) {
                let payload = v8::Object::new(tc);
                let params = v8::Object::new(tc);
                let mk = istr(tc, b"method");
                let pk = istr(tc, b"params");
                let mv = istr(tc, b"Page.windowOpen");
                let k0 = istr(tc, b"url");
                let k1 = istr(tc, b"windowName");
                let k2 = istr(tc, b"windowFeatures");
                let k3 = istr(tc, b"userGesture");
                if let (Some(v0), Some(v1), Some(v2)) = (
                    v8::String::new(tc, &resolved),
                    v8::String::new(tc, &target),
                    v8::String::new(tc, &features),
                ) {
                    let v3 = v8::Boolean::new(tc, true);
                    params.set(tc, k0.into(), v0.into());
                    params.set(tc, k1.into(), v1.into());
                    params.set(tc, k2.into(), v2.into());
                    params.set(tc, k3.into(), v3.into());
                    payload.set(tc, mk.into(), mv.into());
                    payload.set(tc, pk.into(), params.into());
                    if let Some(j) = v8::json::stringify(tc, payload.into()) {
                        let msg = format!("\0__diting_cdp_ev__:{}", j.to_rust_string_lossy(tc));
                        if let Some(ms) = v8::String::new(tc, &msg) {
                            let dbg = istr(tc, b"debug");
                            let _ = cf.call(tc, ops.into(), &[dbg.into(), ms.into()]);
                        }
                    }
                }
            }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_win_post_message_fire(scope, global, args) {
    let undef = v8::undefined(scope);
    let saved = crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, undef.into());
    let dk = istr(scope, b"dispatchEvent");
    if let Some(df) = global.get(scope, dk.into()).and_then(as_fn) {
        let _ = df.call(scope, global.into(), &[args.data()]);
    }
    crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, saved);
});

fn origin_of(url_str: &str) -> String {
    match diting_runtime::whatwg_url_origin_str(url_str) {
        Some(o) if !o.is_empty() => o,
        Some(_) => "null".to_string(),
        None => String::new(),
    }
}

webidl_cb!(fn cb_win_post_message(scope, global, args) {
    if !require_win_this(scope, global, args.this()) {
        return;
    }
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Window", "postMessage") {
        return;
    }
    let opt_or_origin = args.get(1);
    let Some(t) = crate::webidl::iframe::iframe_nav::parse_target_origin_arg(scope, opt_or_origin) else {
        return;
    };
    let transfer_arg = if args.length() >= 3 && !args.get(2).is_undefined() {
        args.get(2)
    } else if opt_or_origin.is_object() && !opt_or_origin.is_null() {
        let tk = istr(scope, b"transfer");
        match as_obj(opt_or_origin).and_then(|o| o.get(scope, tk.into())) {
            Some(v) => v,
            None => return,
        }
    } else {
        v8::undefined(scope).into()
    };
    if !transfer_arg.is_undefined() {
        let iter_sym = v8::Symbol::get_iterator(scope);
        let is_iterable = as_obj(transfer_arg)
            .and_then(|o| o.get(scope, iter_sym.into()))
            .is_some_and(|m| m.is_function());
        if !is_iterable {
            crate::webidl::core::convert::throw_type_error(
                scope,
                "Failed to execute 'postMessage' on 'Window': The provided value cannot be converted to a sequence.",
            );
            return;
        }
    }
    if t != "*" && t != "/" && origin_of(&t).is_empty() {
        let msg = format!(
            "Failed to execute 'postMessage' on 'DOMWindow': Invalid target origin '{t}' in a call to 'postMessage'."
        );
        let exc = crate::webidl::core::convert::new_dom_exception(scope, &msg, "SyntaxError");
        scope.throw_exception(exc);
        return;
    }
    let (cloned_data, ports_arr) = if !transfer_arg.is_undefined() {
        let Some(pair) = crate::webidl::worker::clone_worker::structured_clone_with_transfer_ports(
            scope,
            global,
            args.get(0),
            Some(transfer_arg),
            true,
        ) else {
            return;
        };
        pair
    } else {
        let Some(cloned) =
            crate::webidl::worker::clone_worker::structured_clone_value(scope, global, args.get(0))
        else {
            return;
        };
        (cloned, v8::Array::new(scope, 0))
    };
    let sender_win = crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global);
    let sender_origin = crate::webidl::iframe::iframe_nav::window_origin(scope, global, sender_win, "null");
    let lk = istr(scope, b"location");
    let hk = istr(scope, b"href");
    let self_href = global
        .get(scope, lk.into())
        .and_then(as_obj)
        .and_then(|l| l.get(scope, hk.into()))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string());
    let target_origin = origin_of(&self_href);
    if t != "*" {
        if t == "/" {
            if target_origin.is_empty() || target_origin != sender_origin {
                return;
            }
        } else {
            let t_origin = origin_of(&t);
            if t_origin != target_origin {
                return;
            }
        }
    }
    let mk = istr(scope, b"MessageEvent");
    let Some(mc) = global.get(scope, mk.into()).and_then(as_fn) else {
        return;
    };
    let init = v8::Object::new(scope);
    let dk = istr(scope, b"data");
    let ok = istr(scope, b"origin");
    let sk = istr(scope, b"source");
    let pk = istr(scope, b"ports");
    let os = v8::String::new(scope, &sender_origin).unwrap();
    let src_proxy =
        crate::webidl::iframe::iframe_nav::window_proxy_for_receiver(scope, global, sender_win, None);
    if cloned_data.is_undefined() {
        let rk = istr(scope, b"__rawUndefinedData");
        let tv = v8::Boolean::new(scope, true);
        init.set(scope, rk.into(), tv.into());
    }
    init.set(scope, dk.into(), cloned_data);
    init.set(scope, ok.into(), os.into());
    init.set(scope, sk.into(), src_proxy);
    init.set(scope, pk.into(), ports_arr.into());
    let mt = istr(scope, b"message");
    let Some(ev) = mc.new_instance(scope, &[mt.into(), init.into()]) else {
        return;
    };
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        let tv = v8::Boolean::new(scope, true);
        st.set_index(scope, crate::native::event::S_TRUSTED, tv.into());
    }
    if let Some(cb) = v8::Function::builder_raw(cb_win_post_message_fire)
        .data(ev.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let rmk = istr(scope, b"_runAsMacrotask");
        if let Some(rm_fn) = global.get(scope, rmk.into()).and_then(as_fn) {
            let _ = rm_fn.call(scope, global.into(), &[cb.into()]);
        } else if let Some(res) = v8::PromiseResolver::new(scope) {
            let p = res.get_promise(scope);
            let u = v8::undefined(scope);
            res.resolve(scope, u.into());
            let _ = p.then(scope, cb);
        }
    }
});

pub fn install_window_misc(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let entries: &[(&str, RawCb, i32)] = &[
        ("focus", cb_win_noop_branded, 0),
        ("blur", cb_win_noop_branded, 0),
        ("print", cb_win_noop_branded, 0),
        ("alert", cb_win_alert, 1),
        ("confirm", cb_win_confirm, 1),
        ("prompt", cb_win_prompt, 2),
        ("open", cb_win_open, 3),
        ("close", cb_win_noop_branded, 0),
        ("stop", cb_win_stop, 0),
        ("postMessage", cb_win_post_message, 2),
    ];
    for &(name, cb, len) in entries {
        if let Some(f) = make_native_fn(scope, cb, name, len, None) {
            let k = v8::String::new(scope, name).unwrap();
            global.set(scope, k.into(), f.into());
        }
    }
}
