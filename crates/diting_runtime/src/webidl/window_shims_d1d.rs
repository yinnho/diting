//! Native Rust implementations of 4 window/CSS/Location/UA JS files (Phase D1d):
//! - `css_static_face.js` (`CSS.supports`, `CSS.escape`, 64 `CSSUnitValue` factories)
//! - `uadata.js` (`NavigatorUAData`)
//! - `location_nav.js` (`__diting_locNavRaw`, `__diting_locNav`, `_locationObj` setters & `assign`/`replace`)
//! - `window_misc.js` (`focus`/`blur`/`print`/`alert`/`confirm`/`prompt`/`open`/`close`/`stop`/`postMessage`)

use super::convert::throw_type_error as fail;
use super::finalize::obj_helpers;
use super::finalize_window::{make_native_fn, RawCb};
use super::htmlelement_api::get_own_desc;
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{define_accessor, seat_proto_order};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn window_shims_d1d_external_refs() -> [RawCb; 25] {
    [
        cb_css_supports,
        cb_css_escape,
        cb_css_unit_factory,
        cb_uadata_ctor,
        cb_uadata_brands,
        cb_uadata_mobile,
        cb_uadata_platform,
        cb_uadata_high_entropy,
        cb_uadata_to_json,
        cb_loc_nav_raw,
        cb_loc_nav,
        cb_loc_href_set,
        cb_loc_assign,
        cb_loc_replace,
        cb_loc_part_set,
        cb_loc_hash_set,
        cb_win_noop,
        cb_win_alert,
        cb_win_confirm,
        cb_win_prompt,
        cb_win_open,
        cb_win_post_message,
        cb_win_post_message_fire,
        cb_win_stop,
        cb_w1d_unused_1,
    ]
}

unsafe extern "C" fn cb_win_stop(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    // Cancel active EventSource instances and dispatch a trusted `error` event (HTML §9.2.2).
    let es_key = v8::String::new(scope, "__diting_liveES").unwrap();
    if let Some(live_es) = global
        .get(scope, es_key.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let arr = live_es.as_array(scope);
        for i in 0..arr.length() {
            let Some(es) = arr
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let close_k = v8::String::new(scope, "close").unwrap();
            if let Some(close_fn) = es
                .get(scope, close_k.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                v8::tc_scope!(let tc, scope);
                let _ = close_fn.call(tc, es.into(), &[]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
            let ev_k = v8::String::new(scope, "Event").unwrap();
            let de_k = v8::String::new(scope, "dispatchEvent").unwrap();
            if let (Some(ev_ctor), Some(de_fn)) = (
                global
                    .get(scope, ev_k.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                es.get(scope, de_k.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                v8::tc_scope!(let tc, scope);
                let err_s = v8::String::new(tc, "error").unwrap();
                if let Some(ev) = ev_ctor.new_instance(tc, &[err_s.into()]) {
                    let es_fn_k = v8::String::new(tc, "_eventState").unwrap();
                    if let Some(es_fn) = global
                        .get(tc, es_fn_k.into())
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let kt = v8::String::new(tc, "isTrusted").unwrap();
                        let bt = v8::Boolean::new(tc, true);
                        let _ = es_fn.call(tc, global.into(), &[ev.into(), kt.into(), bt.into()]);
                    }
                    let _ = de_fn.call(tc, es.into(), &[ev.into()]);
                }
                if tc.has_caught() {
                    tc.reset();
                }
            }
        }
    }
    // Invoke any registered stop hooks (e.g. XHR abort-on-stop).
    let hk_key = v8::String::new(scope, "__diting_onStop").unwrap();
    if let Some(hooks) = global
        .get(scope, hk_key.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let arr = hooks.as_array(scope);
        for i in 0..arr.length() {
            if let Some(f) = arr
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                v8::tc_scope!(let tc, scope);
                let _ = f.call(tc, global.into(), &[]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
        }
    }
}
unsafe extern "C" fn cb_w1d_unused_1(_info: *const FunctionCallbackInfo) {}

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

unsafe extern "C" fn cb_css_supports(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let res = {
        v8::tc_scope!(let tc, scope);
        let ok = v8::String::new(tc, "_OPS").unwrap();
        let fk = v8::String::new(tc, "op_css_supports").unwrap();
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
        let Some(qs) = v8::String::new(tc, &query) else {
            return;
        };
        let val = global
            .get(tc, ok.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|ops| {
                let f = Local::<v8::Function>::try_from(ops.get(tc, fk.into())?).ok()?;
                f.call(tc, ops.into(), &[qs.into()])
            })
            .map(|v| v.boolean_value(tc))
            .unwrap_or(false);
        if tc.has_caught() {
            tc.reset();
            false
        } else {
            val
        }
    };
    rv.set(v8::Boolean::new(scope, res).into());
}

unsafe extern "C" fn cb_css_escape(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        fail(
            scope,
            "Failed to execute 'escape' on 'CSS': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(ss) = args.get(0).to_string(scope) else {
        return;
    };
    let s = ss.to_rust_string_lossy(scope);
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    let first = chars.next();
    if let Some(first_c) = first {
        let second = chars.next();
        let is_only_char = second.is_none();
        let push_escaped = |out: &mut String, idx: usize, c: char| {
            let code = c as u32;
            if code == 0 {
                out.push('\u{FFFD}');
            } else if (0x0001..=0x001F).contains(&code)
                || code == 0x007F
                || (idx == 0 && c.is_ascii_digit())
                || (idx == 1 && first_c == '-' && c.is_ascii_digit())
            {
                use std::fmt::Write as _;
                let _ = write!(out, "\\{code:x} ");
            } else if idx == 0 && c == '-' && is_only_char {
                out.push_str("\\-");
            } else if code >= 0x0080 || c == '-' || c == '_' || c.is_ascii_alphanumeric() {
                out.push(c);
            } else {
                out.push('\\');
                out.push(c);
            }
        };
        push_escaped(&mut out, 0, first_c);
        if let Some(second_c) = second {
            push_escaped(&mut out, 1, second_c);
            for (offset, c) in chars.enumerate() {
                push_escaped(&mut out, offset + 2, c);
            }
        }
    }
    let Some(res) = v8::String::new(scope, &out) else {
        let msg = v8::String::new(scope, "Invalid string length").unwrap();
        let err = v8::Exception::range_error(scope, msg);
        scope.throw_exception(err);
        return;
    };
    ReturnValue::from_function_callback_info(info).set(res.into());
}

unsafe extern "C" fn cb_css_unit_factory(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let name = CSS_UNIT_FACTORIES.get(idx).copied().unwrap_or("px");
    if args.length() < 1 {
        fail(
            scope,
            &format!(
                "Failed to execute '{name}' on 'CSS': 1 argument required, but only 0 present."
            ),
        );
        return;
    }
    let Some(n) = args.get(0).number_value(scope) else {
        return;
    };
    if !n.is_finite() {
        fail(
            scope,
            &format!(
                "Failed to execute '{name}' on 'CSS': The provided double value is non-finite."
            ),
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let ck = v8::String::new(scope, "CSSUnitValue").unwrap();
    if let Some(ctor) = global
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let nv = v8::Number::new(scope, n);
        let unit = v8::String::new(scope, &name.to_ascii_lowercase()).unwrap();
        if let Some(inst) = ctor.new_instance(scope, &[nv.into(), unit.into()]) {
            ReturnValue::from_function_callback_info(info).set(inst.into());
        }
    }
}

pub fn install_css_static_face(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let css = v8::Object::new(scope);
    if let Some(sf) = make_native_fn(scope, cb_css_supports, "supports", 2, None) {
        let k = v8::String::new(scope, "supports").unwrap();
        css.set(scope, k.into(), sf.into());
    }
    if let Some(ef) = make_native_fn(scope, cb_css_escape, "escape", 1, None) {
        let k = v8::String::new(scope, "escape").unwrap();
        css.set(scope, k.into(), ef.into());
    }
    for (i, &name) in CSS_UNIT_FACTORIES.iter().enumerate() {
        let d = v8::Integer::new(scope, i as i32);
        if let Some(f) = make_native_fn(scope, cb_css_unit_factory, name, 1, Some(d.into())) {
            let k = v8::String::new(scope, name).unwrap();
            let _ = css.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
    }
    let ck = v8::String::new(scope, "CSS").unwrap();
    global.set(scope, ck.into(), css.into());
}

// ---------------------------------------------------------------------------
// 2. uadata.js (NavigatorUAData)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_uadata_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    fail(
        scope,
        "Failed to construct 'NavigatorUAData': Illegal constructor",
    );
}

fn call_global_0<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let k = v8::String::new(scope, name).unwrap();
    let f = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    f.call(scope, global.into(), &[])
}

fn call_global_1<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    name: &str,
    a0: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let k = v8::String::new(scope, name).unwrap();
    let f = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    f.call(scope, global.into(), &[a0])
}

unsafe extern "C" fn cb_uadata_brands(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let maj = call_global_0(scope, global, "__ditingChromeMajorFromUA")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let mv = v8::Number::new(scope, maj);
    if let Some(res) = call_global_1(scope, global, "__ditingBrandList", mv.into()) {
        ReturnValue::from_function_callback_info(info).set(res);
    }
}

unsafe extern "C" fn cb_uadata_mobile(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, false).into());
}

unsafe extern "C" fn cb_uadata_platform(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(v) = call_global_0(scope, global, "__ditingUADataPlatformFromUA") {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

unsafe extern "C" fn cb_uadata_high_entropy(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let promise = resolver.get_promise(scope);
    let plat = call_global_0(scope, global, "__ditingUADataPlatformFromUA")
        .unwrap_or_else(|| v8::String::empty(scope).into());
    let dev =
        call_global_0(scope, global, "_getFp").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let maj_v = call_global_0(scope, global, "__ditingChromeMajorFromUA")
        .unwrap_or_else(|| v8::String::empty(scope).into());
    let maj_str = maj_v.to_rust_string_lossy(scope);
    let maj_num = maj_v.number_value(scope).unwrap_or(0.0);
    let maj_num_v = v8::Number::new(scope, maj_num);
    let fbk = v8::String::new(scope, "__DITING_FULL_BUILD").unwrap();
    let maj_key = v8::String::new(scope, &maj_str).unwrap();
    let build_v = global
        .get(scope, fbk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|o| o.get(scope, maj_key.into()))
        .filter(|v| v.boolean_value(scope))
        .or_else(|| call_global_1(scope, global, "__ditingNearestBuild", maj_num_v.into()))
        .unwrap_or_else(|| v8::String::empty(scope).into());
    let build_str = build_v.to_rust_string_lossy(scope);
    let brands_for_full = call_global_1(scope, global, "__ditingBrandList", maj_num_v.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let full_arr = if let Some(arr) = brands_for_full {
        let out = v8::Array::new(scope, arr.length() as i32);
        let bk = v8::String::new(scope, "brand").unwrap();
        let vk = v8::String::new(scope, "version").unwrap();
        for i in 0..arr.length() {
            if let Some(b) = arr
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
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
    let arch = dev_field(scope, dev, "arch");
    let bitness = dev_field(scope, dev, "bitness");
    let pv = dev_field(scope, dev, "platformVersion");
    let ufv = v8::String::new(scope, &format!("{maj_str}.0.{build_str}")).unwrap();
    let empty = v8::String::empty(scope);
    let fv = v8::Boolean::new(scope, false);
    let ff_desk = v8::String::new(scope, "Desktop").unwrap();
    let ff_arr = v8::Array::new_with_elements(scope, &[ff_desk.into()]);
    for (k, v) in [
        ("architecture", arch),
        ("bitness", bitness),
        ("brands", brands),
        ("formFactors", ff_arr.into()),
        ("fullVersionList", full_arr.into()),
        ("mobile", fv.into()),
        ("model", empty.into()),
        ("platform", plat),
        ("platformVersion", pv),
        ("uaFullVersion", ufv.into()),
        ("wow64", fv.into()),
    ] {
        let ks = v8::String::new(scope, k).unwrap();
        res.set(scope, ks.into(), v);
    }
    resolver.resolve(scope, res.into());
    ReturnValue::from_function_callback_info(info).set(promise.into());
}

unsafe extern "C" fn cb_uadata_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let out = v8::Object::new(scope);
    for k in ["brands", "mobile", "platform"] {
        let ks = v8::String::new(scope, k).unwrap();
        let v = this
            .get(scope, ks.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        out.set(scope, ks.into(), v);
    }
    ReturnValue::from_function_callback_info(info).set(out.into());
}

pub fn install_uadata(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(ctor) = make_ctor(scope, cb_uadata_ctor, "NavigatorUAData", 0, None) else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    if let Some(proto) = ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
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
            let k = v8::String::new(scope, "getHighEntropyValues").unwrap();
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
        if let Some(f) = make_native_fn(scope, cb_uadata_to_json, "toJSON", 0, None) {
            let k = v8::String::new(scope, "toJSON").unwrap();
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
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
    let gk = v8::String::new(scope, "NavigatorUAData").unwrap();
    global.set(scope, gk.into(), ctor.into());
}

// ---------------------------------------------------------------------------
// 3. location_nav.js
// ---------------------------------------------------------------------------

fn loc_scroll_to_fragment(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>, href: &str) {
    let Some((_, raw_frag)) = href.split_once('#') else {
        return;
    };
    if raw_frag.is_empty() {
        return;
    }
    v8::tc_scope!(let tc, scope);
    let frag = {
        let dck = v8::String::new(tc, "decodeURIComponent").unwrap();
        let rs = v8::String::new(tc, raw_frag).unwrap();
        let dec = global
            .get(tc, dck.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|f| f.call(tc, global.into(), &[rs.into()]));
        if tc.has_caught() {
            tc.reset();
            rs
        } else {
            dec.and_then(|v| v.to_string(tc)).unwrap_or(rs)
        }
    };
    let dk = v8::String::new(tc, "document").unwrap();
    if let Some(doc) = global
        .get(tc, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let gebi = v8::String::new(tc, "getElementById").unwrap();
        let gebn = v8::String::new(tc, "getElementsByName").unwrap();
        let el = doc
            .get(tc, gebi.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|f| f.call(tc, doc.into(), &[frag.into()]))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                doc.get(tc, gebn.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|f| f.call(tc, doc.into(), &[frag.into()]))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|list| list.get_index(tc, 0))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            });
        if let Some(e) = el {
            let siv = v8::String::new(tc, "scrollIntoView").unwrap();
            if let Some(sf) = e
                .get(tc, siv.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = sf.call(tc, e.into(), &[]);
            }
        }
    }
    if tc.has_caught() {
        tc.reset();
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
    let r_val = call_global_1(scope, global, "_resolveUrl", us.into()).unwrap_or(us.into());
    let r = r_val.to_rust_string_lossy(scope);
    let cur = call_global_0(scope, global, "__currentUrl")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let r_base = r.split('#').next().unwrap_or("");
    let cur_base = cur.split('#').next().unwrap_or("");
    if r.contains('#') && r_base == cur_base {
        let normalized = url::Url::parse(&r)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| r.clone());
        if normalized != cur {
            let ready_complete = {
                let dk = v8::String::new(scope, "document").unwrap();
                let rk = v8::String::new(scope, "readyState").unwrap();
                global
                    .get(scope, dk.into())
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|d| d.get(scope, rk.into()))
                    .map(|v| v.to_rust_string_lossy(scope) == "complete")
                    .unwrap_or(true)
            };
            let effective_replace = replace || !ready_complete;
            let hk = v8::String::new(scope, "history").unwrap();
            let mut pop_state: Local<v8::Value> = v8::null(scope).into();
            if let Some(hist) = global
                .get(scope, hk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let empty = v8::String::empty(scope);
                let ns = v8::String::new(scope, &normalized).unwrap();
                if effective_replace {
                    let sk = v8::String::new(scope, "state").unwrap();
                    let st = hist
                        .get(scope, sk.into())
                        .unwrap_or_else(|| v8::null(scope).into());
                    pop_state = st;
                    let rk = v8::String::new(scope, "replaceState").unwrap();
                    if let Some(rf) = hist
                        .get(scope, rk.into())
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let _ = rf.call(scope, hist.into(), &[st, empty.into(), ns.into()]);
                    }
                } else {
                    let pk = v8::String::new(scope, "pushState").unwrap();
                    if let Some(pf) = hist
                        .get(scope, pk.into())
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let nv = v8::null(scope);
                        let _ = pf.call(scope, hist.into(), &[nv.into(), empty.into(), ns.into()]);
                    }
                }
            }
            super::history_mo_d1i::hist_fire_popstate(scope, global, pop_state);
            super::history_mo_d1i::hist_queue_hashchange(scope, global, &cur, &normalized);
        }
        loc_scroll_to_fragment(scope, global, &normalized);
        return;
    }
    let vk = v8::String::new(scope, "__virtualUrl").unwrap();
    let rs = v8::String::new(scope, &r).unwrap();
    global.set(scope, vk.into(), rs.into());
    let ok = v8::String::new(scope, "_OPS").unwrap();
    let ops = global
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if !from_click {
        if let Some(ops) = ops {
            v8::tc_scope!(let tc, scope);
            let ck = v8::String::new(tc, "op_console_msg").unwrap();
            if let Some(cf) = ops
                .get(tc, ck.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let payload = v8::Object::new(tc);
                let mk = v8::String::new(tc, "method").unwrap();
                let pk = v8::String::new(tc, "params").unwrap();
                let mv = v8::String::new(tc, "Page.frameRequestedNavigation").unwrap();
                let params = v8::Object::new(tc);
                let rsk = v8::String::new(tc, "reason").unwrap();
                let uk = v8::String::new(tc, "url").unwrap();
                let dk = v8::String::new(tc, "disposition").unwrap();
                let rsv = v8::String::new(tc, "scriptInitiated").unwrap();
                let dv = v8::String::new(tc, "currentTab").unwrap();
                if let Some(r_js) = v8::String::new(tc, &r) {
                    params.set(tc, rsk.into(), rsv.into());
                    params.set(tc, uk.into(), r_js.into());
                    params.set(tc, dk.into(), dv.into());
                    payload.set(tc, mk.into(), mv.into());
                    payload.set(tc, pk.into(), params.into());
                    if let Some(j) = v8::json::stringify(tc, payload.into()) {
                        let msg = format!("\0__diting_cdp_ev__:{}", j.to_rust_string_lossy(tc));
                        if let Some(ms) = v8::String::new(tc, &msg) {
                            let dbg = v8::String::new(tc, "debug").unwrap();
                            let _ = cf.call(tc, ops.into(), &[dbg.into(), ms.into()]);
                        }
                    }
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
    let nrk = v8::String::new(scope, "__diting_nav_replace").unwrap();
    let nrv = v8::Boolean::new(scope, replace);
    global.set(scope, nrk.into(), nrv.into());
    if let Some(ops) = ops {
        let nk = v8::String::new(scope, "op_navigate").unwrap();
        if let Some(nf) = ops
            .get(scope, nk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let get_s = v8::String::new(scope, "GET").unwrap();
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
    let ik = v8::String::new(scope, "__navigationIntercept").unwrap();
    if let Some(inf) = global
        .get(scope, ik.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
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

unsafe extern "C" fn cb_loc_nav_raw(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let rep = args.get(1).boolean_value(scope);
    let fc = args.get(2).boolean_value(scope);
    loc_go_raw(scope, global, args.get(0), rep, fc);
}

unsafe extern "C" fn cb_loc_nav(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let rep = args.get(1).boolean_value(scope);
    let fc = args.get(2).boolean_value(scope);
    loc_go(scope, global, args.get(0), rep, fc);
}

unsafe extern "C" fn cb_loc_href_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    loc_go(scope, global, args.get(0), false, false);
}

unsafe extern "C" fn cb_loc_assign(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Location", "assign") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    loc_go(scope, global, args.get(0), false, false);
}

unsafe extern "C" fn cb_loc_replace(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Location", "replace") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    loc_go(scope, global, args.get(0), true, false);
}

const LOC_PARTS: [&str; 6] = ["protocol", "host", "hostname", "port", "pathname", "search"];

pub(super) fn is_valid_url_scheme_input(raw: &str) -> bool {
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

unsafe extern "C" fn cb_loc_part_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let Some(&part) = LOC_PARTS.get(idx) else {
        return;
    };
    if part == "protocol" {
        let Some(vs) = args.get(0).to_string(scope) else {
            return;
        };
        let raw = vs.to_rust_string_lossy(scope);
        if !is_valid_url_scheme_input(&raw) {
            super::convert::throw_dom_exception(
                scope,
                "Failed to set the 'protocol' property on 'Location': The scheme of the URL is invalid.",
                "SyntaxError",
            );
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    let href_opt = {
        v8::tc_scope!(let tc, scope);
        let uk = v8::String::new(tc, "URL").unwrap();
        let cur = call_global_0(tc, global, "__currentUrl");
        let sv = args.get(0).to_string(tc);
        let res = (|| {
            let uc = Local::<v8::Function>::try_from(global.get(tc, uk.into())?).ok()?;
            let u = uc.new_instance(tc, &[cur?])?;
            let pk = v8::String::new(tc, part).unwrap();
            u.set(tc, pk.into(), sv?.into());
            let hk = v8::String::new(tc, "href").unwrap();
            u.get(tc, hk.into()).map(|v| v.to_rust_string_lossy(tc))
        })();
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            res
        }
    };
    if let Some(href) = href_opt {
        let hs = v8::String::new(scope, &href).unwrap();
        loc_go(scope, global, hs.into(), false, false);
    }
}

unsafe extern "C" fn cb_loc_hash_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(vs) = args.get(0).to_string(scope) else {
        return;
    };
    let raw = vs.to_rust_string_lossy(scope);
    let stripped = raw.strip_prefix('#').unwrap_or(&raw);
    let global = scope.get_current_context().global(scope);
    let href_opt = {
        v8::tc_scope!(let tc, scope);
        let uk = v8::String::new(tc, "URL").unwrap();
        let cur = call_global_0(tc, global, "__currentUrl");
        let hash_arg = v8::String::new(tc, &format!("#{stripped}")).unwrap();
        let res = (|| {
            let uc = Local::<v8::Function>::try_from(global.get(tc, uk.into())?).ok()?;
            let u = uc.new_instance(tc, &[hash_arg.into(), cur?])?;
            let hk = v8::String::new(tc, "href").unwrap();
            u.get(tc, hk.into()).map(|v| v.to_rust_string_lossy(tc))
        })();
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            res
        }
    };
    if let Some(href) = href_opt {
        let hs = v8::String::new(scope, &href).unwrap();
        loc_go(scope, global, hs.into(), false, false);
    }
}

pub fn install_location_nav(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_loc_nav_raw, "__diting_locNavRaw", 3, None) {
        let k = v8::String::new(scope, "__diting_locNavRaw").unwrap();
        let _ = global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
    }
    if let Some(f) = make_native_fn(scope, cb_loc_nav, "__diting_locNav", 3, None) {
        let k = v8::String::new(scope, "__diting_locNav").unwrap();
        let _ = global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
    }
    let lk = v8::String::new(scope, "_locationObj").unwrap();
    let Some(loc) = global
        .get(scope, lk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(helpers) = obj_helpers(scope, global) else {
        return;
    };
    fn existing_get<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        helpers: &super::finalize::ObjHelpers<'_>,
        loc: Local<'_, v8::Object>,
        name: &str,
    ) -> Option<Local<'s, v8::Function>> {
        let gk = v8::String::new(sc, "get").unwrap();
        get_own_desc(sc, helpers, loc, name)
            .and_then(|d| d.get(sc, gk.into()))
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    }
    let href_get = existing_get(scope, &helpers, loc, "href");
    if let Some(hs) = make_native_fn(scope, cb_loc_href_set, "set href", 1, None) {
        let k: Local<Name> = v8::String::new(scope, "href").unwrap().into();
        define_accessor(scope, loc, k, href_get, Some(hs));
    }
    if let Some(af) = make_native_fn(scope, cb_loc_assign, "assign", 1, None) {
        let k = v8::String::new(scope, "assign").unwrap();
        loc.set(scope, k.into(), af.into());
        super::finalize_ladders::mark_self_arity(scope, af, "Location", "assign", 1, false);
    }
    if let Some(rf) = make_native_fn(scope, cb_loc_replace, "replace", 1, None) {
        let k = v8::String::new(scope, "replace").unwrap();
        loc.set(scope, k.into(), rf.into());
        super::finalize_ladders::mark_self_arity(scope, rf, "Location", "replace", 1, false);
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
        let k: Local<Name> = v8::String::new(scope, "hash").unwrap().into();
        define_accessor(scope, loc, k, hash_get, Some(hs));
    }
}

// ---------------------------------------------------------------------------
// 4. window_misc.js
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_win_noop(_info: *const FunctionCallbackInfo) {}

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
    let ok = v8::String::new(scope, "_OPS").unwrap();
    let fk = v8::String::new(scope, "op_dialog").unwrap();
    v8::tc_scope!(let tc, scope);
    let parsed = (|| {
        let ops = Local::<v8::Object>::try_from(global.get(tc, ok.into())?).ok()?;
        let f = Local::<v8::Function>::try_from(ops.get(tc, fk.into())?).ok()?;
        let ks = v8::String::new(tc, kind).unwrap();
        let ms = v8::String::new(tc, &arg_str).unwrap();
        let ds = v8::String::new(tc, &default_str).unwrap();
        let raw = f.call(tc, ops.into(), &[ks.into(), ms.into(), ds.into()])?;
        let s = raw.to_string(tc)?;
        let v = v8::json::parse(tc, s)?;
        Local::<v8::Object>::try_from(v).ok()
    })();
    if tc.has_caught() {
        tc.reset();
        return (false, None);
    }
    if let Some(o) = parsed {
        let ak = v8::String::new(tc, "accept").unwrap();
        let vk = v8::String::new(tc, "value").unwrap();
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

unsafe extern "C" fn cb_win_alert(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let _ = call_dialog(scope, global, "alert", args.get(0), args.get(1));
}

unsafe extern "C" fn cb_win_confirm(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (accept, _) = call_dialog(scope, global, "confirm", args.get(0), args.get(1));
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, accept).into());
}

unsafe extern "C" fn cb_win_prompt(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (accept, val) = call_dialog(scope, global, "prompt", args.get(0), args.get(1));
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !accept {
        rv.set(v8::null(scope).into());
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
}

unsafe extern "C" fn cb_win_open(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let raw_url = if args.get(0).is_null_or_undefined() {
        String::new()
    } else {
        args.get(0)
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    let resolved = if !raw_url.is_empty() {
        let lk = v8::String::new(scope, "location").unwrap();
        let hk = v8::String::new(scope, "href").unwrap();
        let base = global
            .get(scope, lk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|l| l.get(scope, hk.into()))
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "about:blank".to_string());
        url::Url::parse(&base)
            .ok()
            .and_then(|b| b.join(&raw_url).ok())
            .or_else(|| url::Url::parse(&raw_url).ok())
            .map(|u| u.to_string())
            .unwrap_or(raw_url)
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
        let ok = v8::String::new(tc, "_OPS").unwrap();
        let ck = v8::String::new(tc, "op_console_msg").unwrap();
        if let Some(ops) = global
            .get(tc, ok.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(cf) = ops
                .get(tc, ck.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let payload = v8::Object::new(tc);
                let params = v8::Object::new(tc);
                let mk = v8::String::new(tc, "method").unwrap();
                let pk = v8::String::new(tc, "params").unwrap();
                let mv = v8::String::new(tc, "Page.windowOpen").unwrap();
                let k0 = v8::String::new(tc, "url").unwrap();
                let k1 = v8::String::new(tc, "windowName").unwrap();
                let k2 = v8::String::new(tc, "windowFeatures").unwrap();
                let k3 = v8::String::new(tc, "userGesture").unwrap();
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
                            let dbg = v8::String::new(tc, "debug").unwrap();
                            let _ = cf.call(tc, ops.into(), &[dbg.into(), ms.into()]);
                        }
                    }
                }
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

unsafe extern "C" fn cb_win_post_message_fire(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let undef = v8::undefined(scope);
    let saved = super::iframe_nav_d1n::swap_incumbent_window(scope, global, undef.into());
    let dk = v8::String::new(scope, "dispatchEvent").unwrap();
    if let Some(df) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = df.call(scope, global.into(), &[args.data()]);
    }
    super::iframe_nav_d1n::restore_incumbent_window(scope, global, saved);
}

fn origin_of(url_str: &str) -> String {
    match url::Url::parse(url_str) {
        Ok(u) => {
            let o = u.origin().ascii_serialization();
            if o.is_empty() {
                "null".to_string()
            } else {
                o
            }
        }
        Err(_) => String::new(),
    }
}

unsafe extern "C" fn cb_win_post_message(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Window", "postMessage") {
        return;
    }
    let opt_or_origin = args.get(1);
    let Some(t) = super::iframe_nav_d1n::parse_target_origin_arg(scope, opt_or_origin) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let transfer_arg = if args.length() >= 3 && !args.get(2).is_undefined() {
        args.get(2)
    } else if opt_or_origin.is_object() && !opt_or_origin.is_null() {
        let tk = v8::String::new(scope, "transfer").unwrap();
        match Local::<v8::Object>::try_from(opt_or_origin)
            .ok()
            .and_then(|o| o.get(scope, tk.into()))
        {
            Some(v) => v,
            None => return,
        }
    } else {
        v8::undefined(scope).into()
    };
    if !transfer_arg.is_undefined() {
        let iter_sym = v8::Symbol::get_iterator(scope);
        let is_iterable = Local::<v8::Object>::try_from(transfer_arg)
            .ok()
            .and_then(|o| o.get(scope, iter_sym.into()))
            .is_some_and(|m| m.is_function());
        if !is_iterable {
            super::convert::throw_type_error(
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
        let exc = super::convert::new_dom_exception(scope, &msg, "SyntaxError");
        scope.throw_exception(exc);
        return;
    }
    let (cloned_data, ports_arr) = if !transfer_arg.is_undefined() {
        let Some(pair) = super::clone_worker_d1h::structured_clone_with_transfer_ports(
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
            super::clone_worker_d1h::structured_clone_value(scope, global, args.get(0))
        else {
            return;
        };
        (cloned, v8::Array::new(scope, 0))
    };
    let sender_win = super::iframe_nav_d1n::active_incumbent_window(scope, global);
    let sender_origin = super::iframe_nav_d1n::window_origin(scope, global, sender_win, "null");
    let lk = v8::String::new(scope, "location").unwrap();
    let hk = v8::String::new(scope, "href").unwrap();
    let self_href = global
        .get(scope, lk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    let mk = v8::String::new(scope, "MessageEvent").unwrap();
    let Some(mc) = global
        .get(scope, mk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let init = v8::Object::new(scope);
    let dk = v8::String::new(scope, "data").unwrap();
    let ok = v8::String::new(scope, "origin").unwrap();
    let sk = v8::String::new(scope, "source").unwrap();
    let pk = v8::String::new(scope, "ports").unwrap();
    let os = v8::String::new(scope, &sender_origin).unwrap();
    let src_proxy =
        super::iframe_nav_d1n::window_proxy_for_receiver(scope, global, sender_win, None);
    if cloned_data.is_undefined() {
        let rk = v8::String::new(scope, "__rawUndefinedData").unwrap();
        let tv = v8::Boolean::new(scope, true);
        init.set(scope, rk.into(), tv.into());
    }
    init.set(scope, dk.into(), cloned_data);
    init.set(scope, ok.into(), os.into());
    init.set(scope, sk.into(), src_proxy);
    init.set(scope, pk.into(), ports_arr.into());
    let mt = v8::String::new(scope, "message").unwrap();
    let Some(ev) = mc.new_instance(scope, &[mt.into(), init.into()]) else {
        return;
    };
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        let tv = v8::Boolean::new(scope, true);
        st.set_index(scope, crate::native::event::S_TRUSTED, tv.into());
    }
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let p = res.get_promise(scope);
        let u = v8::undefined(scope);
        res.resolve(scope, u.into());
        if let Some(cb) = v8::Function::builder_raw(cb_win_post_message_fire)
            .data(ev.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let _ = p.then(scope, cb);
        }
    }
}

pub fn install_window_misc(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let entries: &[(&str, RawCb, i32)] = &[
        ("focus", cb_win_noop, 0),
        ("blur", cb_win_noop, 0),
        ("print", cb_win_noop, 0),
        ("alert", cb_win_alert, 1),
        ("confirm", cb_win_confirm, 1),
        ("prompt", cb_win_prompt, 2),
        ("open", cb_win_open, 3),
        ("close", cb_win_noop, 0),
        ("stop", cb_win_stop, 0),
        ("postMessage", cb_win_post_message, 2),
    ];
    for &(name, cb, len) in entries {
        if let Some(f) = make_native_fn(scope, cb, name, len, None) {
            let k = v8::String::new(scope, name).unwrap();
            global.set(scope, k.into(), f.into());
            if name == "postMessage" {
                super::finalize_ladders::mark_self_arity(
                    scope,
                    f,
                    "Window",
                    "postMessage",
                    1,
                    false,
                );
            }
        }
    }
}
