//! Native Rust implementations of 7 WebAPI / SVG / Speech / PI JS files (Phase D1c):
//! - `cookie_gate.js` (`__cookieGate`)
//! - `crypto_fallback.js` (`globalThis.crypto`: `getRandomValues`, `randomUUID`)
//! - `selection_range.js` (dead fallback superseded by `range_selection.js`)
//! - `performance_observer.js` (dead fallback superseded by `performance.js`)
//! - `svg_tags.js` (`__diting_svgTagMap`, `__diting_mathElementClass`, `__diting_htmlTagMap`)
//! - `speech_gaps.js` (`SpeechSynthesisVoice`, `SpeechSynthesisEvent`, `SpeechSynthesisErrorEvent`)
//! - `pi_attrs.js` (`ProcessingInstruction.prototype` Chrome 157 pseudo-attributes)

use super::convert::{
    illegal_invocation as illegal, throw_dom_exception, throw_type_error as fail,
};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{
    alloc_pair_slot, alloc_patch_slot, def_method_if_missing, define_accessor, new_wm,
    obj_create_proto, proto_of, require_args, seat_proto_order,
};
use super::v8_util::{
    as_fn, as_obj, idx_obj, idx_u32, istr, read_slot_arr, read_slot_obj, webidl_cb,
};
use super::value_families::{is_instance_of_global, reflect_construct};
use regex::Regex;
use std::sync::OnceLock;
use v8::{Local, Name, PropertyAttribute};

pub(crate) fn webapi_shims_d1c_external_refs() -> [RawCb; 17] {
    [
        cb_cookie_gate,
        cb_crypto_get_random_values,
        cb_crypto_random_uuid,
        cb_math_el_class,
        cb_speech_voice_get,
        cb_make_speech_voice,
        cb_is_speech_voice,
        cb_speech_ev_ctor,
        cb_speech_ev_get,
        cb_pi_get_attr,
        cb_pi_get_attr_names,
        cb_pi_has_attr,
        cb_pi_has_attrs,
        cb_pi_remove_attr,
        cb_pi_set_attr,
        cb_pi_toggle_attr,
        cb_d1c_unused,
    ]
}

unsafe extern "C" fn cb_d1c_unused(_info: *const v8::FunctionCallbackInfo) {}

// ---------------------------------------------------------------------------
// 1. cookie_gate.js
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_cookie_gate(scope, args) {
    let setting = args.get(0).boolean_value(scope);
    let global = scope.get_current_context().global(scope);
    let ok = {
        v8::tc_scope!(let tc, scope);
        let dpk = istr(tc, b"_domParse");
        let cmd = istr(tc, b"document_url");
        let raw_url = global
            .get(tc, dpk.into())
            .and_then(as_fn)
            .and_then(|f| f.call(tc, global.into(), &[cmd.into()]))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(tc));
        if tc.has_caught() {
            tc.reset();
        }
        raw_url
            .and_then(|u| url::Url::parse(&u).ok())
            .map(|u| matches!(u.scheme(), "http" | "https"))
            .unwrap_or(false)
    };
    if !ok {
        let action = if setting {
            "set the 'cookie' property on 'Document'"
        } else {
            "read the 'cookie' property from 'Document'"
        };
        throw_dom_exception(
            scope,
            &format!("Failed to {action}: Access is denied for this document."),
            "SecurityError",
        );
    }
});

pub fn install_cookie_gate(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_cookie_gate, "__cookieGate", 1, None) {
        install_hidden_val(scope, global, "__cookieGate", f.into());
    }
}

// ---------------------------------------------------------------------------
// 2. crypto_fallback.js
// ---------------------------------------------------------------------------

fn check_crypto_receiver(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_v: Local<'_, v8::Value>,
) -> bool {
    let ck = istr(scope, b"crypto");
    if global
        .get(scope, ck.into())
        .is_some_and(|c| c.strict_equals(this_v))
    {
        return true;
    }
    let msg = istr(scope, b"Illegal invocation");
    let err = v8::Exception::type_error(scope, msg);
    scope.throw_exception(err);
    false
}

webidl_cb!(fn cb_crypto_get_random_values(scope, global, args, mut rv) {
    if !check_crypto_receiver(scope, global, args.this().into()) {
        return;
    }
    if args.length() < 1 {
        let msg = v8::String::new(
            scope,
            "Failed to execute 'getRandomValues' on 'Crypto': 1 argument required, but only 0 present.",
        )
        .unwrap();
        let err = v8::Exception::type_error(scope, msg);
        scope.throw_exception(err);
        return;
    }
    let arr_val = args.get(0);
    let is_int_typed = arr_val.is_array_buffer_view()
        && !arr_val.is_data_view()
        && !arr_val.is_float32_array()
        && !arr_val.is_float64_array()
        && !arr_val.is_float16_array();
    if !is_int_typed {
        throw_dom_exception(
            scope,
            "The provided ArrayBufferView is not an integer-typed array",
            "TypeMismatchError",
        );
        return;
    }
    let Ok(view) = Local::<v8::ArrayBufferView>::try_from(arr_val) else {
        return;
    };
    let byte_len = view.byte_length();
    if byte_len > 65536 {
        throw_dom_exception(
            scope,
            "The requested length exceeds 65536 bytes",
            "QuotaExceededError",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let ok = istr(scope, b"_OPS");
    let rk = istr(scope, b"op_random_bytes");
    let Some(ops) = global.get(scope, ok.into()).and_then(as_obj) else {
        return;
    };
    let Some(rf) = ops.get(scope, rk.into()).and_then(as_fn) else {
        return;
    };
    let len_v = v8::Integer::new_from_unsigned(scope, byte_len as u32);
    let Some(bytes_v) = rf.call(scope, ops.into(), &[len_v.into()]) else {
        return;
    };
    let uk = istr(scope, b"Uint8Array");
    let bk = istr(scope, b"buffer");
    let bok = istr(scope, b"byteOffset");
    let blk = istr(scope, b"byteLength");
    let sk = istr(scope, b"set");
    let view_obj: Local<v8::Object> = view.into();
    if let (Some(u8c), Some(buf), Some(bo), Some(bl)) = (
        global.get(scope, uk.into()).and_then(as_fn),
        view_obj.get(scope, bk.into()),
        view_obj.get(scope, bok.into()),
        view_obj.get(scope, blk.into()),
    ) {
        if let Some(u8v) = u8c.new_instance(scope, &[buf, bo, bl]) {
            if let Some(sf) = u8v.get(scope, sk.into()).and_then(as_fn) {
                let _ = sf.call(scope, u8v.into(), &[bytes_v]);
            }
        }
    }
    rv.set(arr_val);
});

webidl_cb!(fn cb_crypto_random_uuid(scope, global, args, mut rv) {
    if !check_crypto_receiver(scope, global, args.this().into()) {
        return;
    }
    let ok = istr(scope, b"_OPS");
    let rk = istr(scope, b"op_random_bytes");
    let Some(ops) = global.get(scope, ok.into()).and_then(as_obj) else {
        return;
    };
    let Some(rf) = ops.get(scope, rk.into()).and_then(as_fn) else {
        return;
    };
    let sixteen = v8::Integer::new(scope, 16);
    let Some(bytes_v) = rf.call(scope, ops.into(), &[sixteen.into()]) else {
        return;
    };
    let Some(bytes_obj) = as_obj(bytes_v) else {
        return;
    };
    let mut b = [0u8; 16];
    for (i, slot) in b.iter_mut().enumerate() {
        *slot = idx_u32(scope, bytes_obj, i as u32).unwrap_or(0) as u8;
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let uuid = format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    );
    let s = v8::String::new(scope, &uuid).unwrap();
    rv.set(s.into());
});

pub fn install_crypto_fallback(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let ck = istr(scope, b"crypto");
    if global
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let obj = v8::Object::new(scope);
    if let Some(f) = make_native_fn(
        scope,
        cb_crypto_get_random_values,
        "getRandomValues",
        1,
        None,
    ) {
        let k = istr(scope, b"getRandomValues");
        obj.set(scope, k.into(), f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_crypto_random_uuid, "randomUUID", 0, None) {
        let k = istr(scope, b"randomUUID");
        obj.set(scope, k.into(), f.into());
    }
    global.set(scope, ck.into(), obj.into());
}

// ---------------------------------------------------------------------------
// 3. svg_tags.js
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_math_el_class(scope, global, args, mut rv) {
    let cell_slot = args.data().int32_value(scope).unwrap_or(-1);
    let cell = read_slot_arr(scope, global, cell_slot);
if let Some(c) = cell {
        if let Some(cached) = c.get_index(scope, 0) {
            if cached.is_function() {
                rv.set(cached);
                return;
            }
        }
    }
    let mk = istr(scope, b"MathMLElement");
    let ek = istr(scope, b"Element");
    let m_ctor = global.get(scope, mk.into()).filter(|v| v.is_function());
    let m_proto = proto_of(scope, global, "MathMLElement");
    if let (Some(mc), Some(mp)) = (m_ctor, m_proto) {
        let _ = crate::dom_wrapper::get_or_attach_dom_allocator(scope, mp);
        if let Some(c) = cell {
            c.set_index(scope, 0, mc);
        }
        rv.set(mc);
        return;
    }
    if let Some(ec) = global.get(scope, ek.into()) {
        rv.set(ec);
    }
});

const SVG_TAG_WIRING: &[(&str, &str)] = &[
    ("animateMotion", "SVGAnimateMotionElement"),
    ("animateTransform", "SVGAnimateTransformElement"),
    ("feBlend", "SVGFEBlendElement"),
    ("feColorMatrix", "SVGFEColorMatrixElement"),
    ("feComponentTransfer", "SVGFEComponentTransferElement"),
    ("feComposite", "SVGFECompositeElement"),
    ("feConvolveMatrix", "SVGFEConvolveMatrixElement"),
    ("feDiffuseLighting", "SVGFEDiffuseLightingElement"),
    ("feDisplacementMap", "SVGFEDisplacementMapElement"),
    ("feDistantLight", "SVGFEDistantLightElement"),
    ("feFlood", "SVGFEFloodElement"),
    ("feFuncA", "SVGFEFuncAElement"),
    ("feFuncB", "SVGFEFuncBElement"),
    ("feFuncG", "SVGFEFuncGElement"),
    ("feFuncR", "SVGFEFuncRElement"),
    ("feGaussianBlur", "SVGFEGaussianBlurElement"),
    ("feImage", "SVGFEImageElement"),
    ("feMerge", "SVGFEMergeElement"),
    ("feMergeNode", "SVGFEMergeNodeElement"),
    ("feMorphology", "SVGFEMorphologyElement"),
    ("feOffset", "SVGFEOffsetElement"),
    ("fePointLight", "SVGFEPointLightElement"),
    ("feSpecularLighting", "SVGFESpecularLightingElement"),
    ("feSpotLight", "SVGFESpotLightElement"),
    ("feTile", "SVGFETileElement"),
    ("feTurbulence", "SVGFETurbulenceElement"),
    ("filter", "SVGFilterElement"),
    ("mask", "SVGMaskElement"),
    ("metadata", "SVGMetadataElement"),
    ("mpath", "SVGMPathElement"),
    ("script", "SVGScriptElement"),
    ("set", "SVGSetElement"),
    ("textPath", "SVGTextPathElement"),
    ("view", "SVGViewElement"),
];

const HTML_TAG_WIRING: &[(&str, &str)] = &[
    ("applet", "HTMLUnknownElement"),
    ("bgsound", "HTMLUnknownElement"),
    ("blink", "HTMLUnknownElement"),
    ("data", "HTMLDataElement"),
    ("frameset", "HTMLFrameSetElement"),
    ("image", "HTMLUnknownElement"),
    ("isindex", "HTMLUnknownElement"),
    ("keygen", "HTMLUnknownElement"),
    ("listing", "HTMLPreElement"),
    ("menuitem", "HTMLUnknownElement"),
    ("multicol", "HTMLUnknownElement"),
    ("nextid", "HTMLUnknownElement"),
    ("picture", "HTMLPictureElement"),
    ("spacer", "HTMLUnknownElement"),
    ("svg", "HTMLUnknownElement"),
    ("xmp", "HTMLPreElement"),
];

fn wire_tag_map(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    map_name: &str,
    base_name: &str,
    entries: &[(&str, &str)],
) {
    let mk = v8::String::new(scope, map_name).unwrap();
    let bk = v8::String::new(scope, base_name).unwrap();
    let Some(map) = global.get(scope, mk.into()).and_then(as_obj) else {
        return;
    };
    if !global
        .get(scope, bk.into())
        .map(|v| v.is_function())
        .unwrap_or(false)
    {
        return;
    }
    let gk = istr(scope, b"get");
    let sk = istr(scope, b"set");
    let pk = istr(scope, b"prototype");
    let Some(map_get) = map.get(scope, gk.into()).and_then(as_fn) else {
        return;
    };
    let Some(map_set) = map.get(scope, sk.into()).and_then(as_fn) else {
        return;
    };
    for &(tag, iface) in entries {
        let ik = v8::String::new(scope, iface).unwrap();
        let Some(c_ctor) = global.get(scope, ik.into()).and_then(as_obj) else {
            continue;
        };
        let Some(c_proto) = c_ctor.get(scope, pk.into()).and_then(as_obj) else {
            continue;
        };
        let _ = crate::dom_wrapper::get_or_attach_dom_allocator(scope, c_proto);
        let ts = v8::String::new(scope, tag).unwrap();
        if let Some(existing) = map_get
            .call(scope, map.into(), &[ts.into()])
            .and_then(as_obj)
        {
            if existing
                .get(scope, pk.into())
                .map(|p| p.strict_equals(c_proto.into()))
                .unwrap_or(false)
            {
                continue;
            }
        }
        let _ = map_set.call(scope, map.into(), &[ts.into(), c_ctor.into()]);
    }
}

pub fn install_svg_tags(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    wire_tag_map(
        scope,
        global,
        "__diting_svgTagMap",
        "SVGElement",
        SVG_TAG_WIRING,
    );
    let cell = v8::Array::new(scope, 1);
    let cell_slot = alloc_patch_slot(scope, global, cell.into());
    let csmi = v8::Integer::new(scope, cell_slot);
    if let Some(mf) = make_native_fn(
        scope,
        cb_math_el_class,
        "__diting_mathElementClass",
        0,
        Some(csmi.into()),
    ) {
        install_hidden_val(scope, global, "__diting_mathElementClass", mf.into());
    }
    wire_tag_map(
        scope,
        global,
        "__diting_htmlTagMap",
        "HTMLElement",
        HTML_TAG_WIRING,
    );
}

// ---------------------------------------------------------------------------
// 4. speech_gaps.js
// ---------------------------------------------------------------------------

const VOICE_KEYS: [&str; 5] = ["voiceURI", "name", "lang", "localService", "default"];

webidl_cb!(fn cb_speech_voice_get(scope, args, mut rv) {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let wm_slot = packed >> 3;
    let key_idx = (packed & 0x7) as usize;
    let global = scope.get_current_context().global(scope);
    let Some(wm) = read_slot_obj(scope, global, wm_slot) else {
        illegal(scope);
        return;
    };
    let this = args.this();
    let Some(rec) = wm_get(scope, wm, this.into()).and_then(as_obj) else {
        illegal(scope);
        return;
    };
    let Some(&key) = VOICE_KEYS.get(key_idx) else {
        return;
    };
    let kk = v8::String::new(scope, key).unwrap();
    if let Some(v) = rec.get(scope, kk.into()) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_make_speech_voice(scope, global, args, mut rv) {
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let Some(pair) = read_slot_arr(scope, global, idx) else {
        return;
    };
    let Some(vp) = idx_obj(scope, pair, 0) else {
        return;
    };
    let Some(wm) = idx_obj(scope, pair, 1) else {
        return;
    };
    let Some(v) = obj_create_proto(scope, vp) else {
        return;
    };
    let rec = v8::Object::new(scope);
    let name = args.get(0);
    let lang = args.get(1);
    let local = v8::Boolean::new(scope, args.get(2).boolean_value(scope));
    let def = v8::Boolean::new(scope, args.get(3).boolean_value(scope));
    let k0 = istr(scope, b"voiceURI");
    let k1 = istr(scope, b"name");
    let k2 = istr(scope, b"lang");
    let k3 = istr(scope, b"localService");
    let k4 = istr(scope, b"default");
    rec.set(scope, k0.into(), name);
    rec.set(scope, k1.into(), name);
    rec.set(scope, k2.into(), lang);
    rec.set(scope, k3.into(), local.into());
    rec.set(scope, k4.into(), def.into());
    wm_set(scope, wm, v.into(), rec.into());
    rv.set(v.into());
});

webidl_cb!(fn cb_is_speech_voice(scope, global, args, mut rv) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let o = args.get(0);
    let hit = o.is_object()
        && read_slot_obj(scope, global, wm_slot)
            .and_then(|wm| wm_get(scope, wm, o))
            .map(|v| !v.is_undefined())
            .unwrap_or(false);
    rv.set(v8::Boolean::new(scope, hit).into());
});

const SPEECH_ERRS: &[&str] = &[
    "canceled",
    "interrupted",
    "audio-busy",
    "audio-hardware",
    "network",
    "synthesis-unavailable",
    "synthesis-failed",
    "language-unavailable",
    "voice-unavailable",
    "text-too-long",
    "invalid-argument",
    "not-allowed",
];

const SPEECH_EV_KEYS: [&str; 6] = [
    "utterance",
    "charIndex",
    "charLength",
    "elapsedTime",
    "name",
    "error",
];

fn speech_ulong(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    member: &str,
    dict: &str,
    ctor: &str,
) -> Option<u32> {
    let n = v.number_value(scope)?.trunc();
    if !n.is_finite() || n < 0.0 || n > 4_294_967_295.0 {
        fail(
            scope,
            &format!(
                "Failed to construct '{ctor}': Failed to read the '{member}' property from '{dict}': Value is outside the 'unsigned long' value range."
            ),
        );
        return None;
    }
    Some(n as u32)
}

webidl_cb!(fn cb_speech_ev_ctor(scope, args, mut rv) {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let wm_slot = packed >> 1;
    let with_error = (packed & 1) != 0;
    let (n, dict) = if with_error {
        ("SpeechSynthesisErrorEvent", "SpeechSynthesisErrorEventInit")
    } else {
        ("SpeechSynthesisEvent", "SpeechSynthesisEventInit")
    };
    if !args.is_construct_call() {
        fail(
            scope,
            &format!(
                "Failed to construct '{n}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."
            ),
        );
        return;
    }
    if args.length() < 2 {
        fail(
            scope,
            &format!(
                "Failed to construct '{n}': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    let init_v = args.get(1);
    let Some(init) = as_obj(init_v) else {
        fail(
            scope,
            &format!("Failed to construct '{n}': The provided value is not of type '{dict}'."),
        );
        return;
    };
    let uk = istr(scope, b"utterance");
    let Some(utt) = init.get(scope, uk.into()) else {
        return;
    };
    if utt.is_undefined() {
        fail(
            scope,
            &format!(
                "Failed to construct '{n}': Failed to read the 'utterance' property from '{dict}': Required member is undefined."
            ),
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let iuk = istr(scope, b"__diting_isUtterance");
    if let Some(iuf) = global.get(scope, iuk.into()).and_then(as_fn) {
        if !iuf
            .call(scope, global.into(), &[utt])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            fail(
                scope,
                &format!(
                    "Failed to construct '{n}': Failed to read the 'utterance' property from '{dict}': Failed to convert value to 'SpeechSynthesisUtterance'."
                ),
            );
            return;
        }
    }
    let err_val: Local<v8::Value> = if with_error {
        let ek = istr(scope, b"error");
        let Some(ev) = init.get(scope, ek.into()) else {
            return;
        };
        if ev.is_undefined() {
            fail(
                scope,
                &format!(
                    "Failed to construct '{n}': Failed to read the 'error' property from '{dict}': Required member is undefined."
                ),
            );
            return;
        }
        let Some(es) = ev.to_string(scope) else {
            return;
        };
        let estr = es.to_rust_string_lossy(scope);
        if !SPEECH_ERRS.contains(&estr.as_str()) {
            fail(
                scope,
                &format!(
                    "Failed to construct '{n}': Failed to read the 'error' property from '{dict}': The provided value '{estr}' is not a valid enum value of type SpeechSynthesisErrorCode."
                ),
            );
            return;
        }
        es.into()
    } else {
        v8::undefined(scope).into()
    };
    let nt = args.new_target();
    let Some(ev_inst) = reflect_construct(scope, global, "Event", &[args.get(0), init_v], nt)
    else {
        return;
    };
    let cik = istr(scope, b"charIndex");
    let ci_v = init
        .get(scope, cik.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let char_index = if ci_v.is_undefined() {
        0
    } else {
        let Some(u) = speech_ulong(scope, ci_v, "charIndex", dict, n) else {
            return;
        };
        u
    };
    let clk = istr(scope, b"charLength");
    let cl_v = init
        .get(scope, clk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let char_length = if cl_v.is_undefined() {
        0
    } else {
        let Some(u) = speech_ulong(scope, cl_v, "charLength", dict, n) else {
            return;
        };
        u
    };
    let etk = istr(scope, b"elapsedTime");
    let et_v = init
        .get(scope, etk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let elapsed: f64 = if et_v.is_undefined() {
        0.0
    } else {
        let Some(num) = et_v.number_value(scope) else {
            return;
        };
        f64::from(num as f32)
    };
    let nk = istr(scope, b"name");
    let nm_v = init
        .get(scope, nk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let name_s = if nm_v.is_undefined() {
        v8::String::empty(scope)
    } else {
        match nm_v.to_string(scope) {
            Some(s) => s,
            None => return,
        }
    };
    let rec = v8::Object::new(scope);
    rec.set(scope, uk.into(), utt);
    let civ = v8::Integer::new_from_unsigned(scope, char_index);
    let clv = v8::Integer::new_from_unsigned(scope, char_length);
    let etv = v8::Number::new(scope, elapsed);
    let ek = istr(scope, b"error");
    rec.set(scope, cik.into(), civ.into());
    rec.set(scope, clk.into(), clv.into());
    rec.set(scope, etk.into(), etv.into());
    rec.set(scope, nk.into(), name_s.into());
    rec.set(scope, ek.into(), err_val);
    if let Some(wm) = read_slot_obj(scope, global, wm_slot) {
        wm_set(scope, wm, ev_inst, rec.into());
    }
    rv.set(ev_inst);
});

webidl_cb!(fn cb_speech_ev_get(scope, args, mut rv) {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let wm_slot = packed >> 3;
    let key_idx = (packed & 0x7) as usize;
    let global = scope.get_current_context().global(scope);
    let Some(wm) = read_slot_obj(scope, global, wm_slot) else {
        illegal(scope);
        return;
    };
    let Some(rec) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        illegal(scope);
        return;
    };
    let Some(&key) = SPEECH_EV_KEYS.get(key_idx) else {
        return;
    };
    let kk = v8::String::new(scope, key).unwrap();
    if let Some(v) = rec.get(scope, kk.into()) {
        rv.set(v);
    }
});

pub fn install_speech_gaps(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    // 1. SpeechSynthesisVoice
    if let Some(vp) = proto_of(scope, global, "SpeechSynthesisVoice") {
        if let Some(vs_wm) = new_wm(scope, global) {
            let wm_slot = alloc_patch_slot(scope, global, vs_wm.into());
            for (i, key) in VOICE_KEYS.iter().enumerate() {
                let d = v8::Integer::new(scope, (wm_slot << 3) | i as i32);
                if let Some(g) = make_native_fn(
                    scope,
                    cb_speech_voice_get,
                    &format!("get {key}"),
                    0,
                    Some(d.into()),
                ) {
                    let nk: Local<Name> = v8::String::new(scope, key).unwrap().into();
                    define_accessor(scope, vp, nk, Some(g), None);
                }
            }
            let pair_slot = alloc_pair_slot(scope, global, vp.into(), vs_wm.into());
            let psmi = v8::Integer::new(scope, pair_slot);
            if let Some(mf) = make_native_fn(
                scope,
                cb_make_speech_voice,
                "__diting_speechVoice",
                4,
                Some(psmi.into()),
            ) {
                let k = istr(scope, b"__diting_speechVoice");
                let _ = global.define_own_property(
                    scope,
                    k.into(),
                    mf.into(),
                    PropertyAttribute::DONT_ENUM,
                );
            }
            let wsmi = v8::Integer::new(scope, wm_slot);
            if let Some(isf) = make_native_fn(
                scope,
                cb_is_speech_voice,
                "__diting_isSpeechVoice",
                1,
                Some(wsmi.into()),
            ) {
                let k = istr(scope, b"__diting_isSpeechVoice");
                let _ = global.define_own_property(
                    scope,
                    k.into(),
                    isf.into(),
                    PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }

    // 2. SpeechSynthesisEvent / SpeechSynthesisErrorEvent
    let ek = istr(scope, b"Event");
    let Some(ev_parent) = global.get(scope, ek.into()).and_then(as_fn) else {
        return;
    };
    let Some(ev_proto) = proto_of(scope, global, "SpeechSynthesisEvent") else {
        return;
    };
    let Some(es_wm) = new_wm(scope, global) else {
        return;
    };
    let es_slot = alloc_patch_slot(scope, global, es_wm.into());

    fn build_ev<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        global: Local<v8::Object>,
        es_slot: i32,
        name: &str,
        proto: Local<v8::Object>,
        parent: Local<v8::Function>,
        with_err: bool,
    ) -> Option<Local<'s, v8::Function>> {
        let d = v8::Integer::new(sc, (es_slot << 1) | i32::from(with_err));
        let ctor = make_ctor(sc, cb_speech_ev_ctor, name, 2, Some(d.into()))?;
        let pk = istr(sc, b"prototype");
        let ck = istr(sc, b"constructor");
        ctor.set(sc, pk.into(), proto.into());
        let _ = proto.define_own_property(sc, ck.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
        let _ = ctor.set_prototype(sc, parent.into());
        let indices: &[usize] = if with_err { &[5] } else { &[0, 1, 2, 3, 4] };
        for &i in indices {
            let key = SPEECH_EV_KEYS[i];
            let gd = v8::Integer::new(sc, (es_slot << 3) | i as i32);
            if let Some(g) = make_native_fn(
                sc,
                cb_speech_ev_get,
                &format!("get {key}"),
                0,
                Some(gd.into()),
            ) {
                let nk: Local<Name> = v8::String::new(sc, key).unwrap().into();
                define_accessor(sc, proto, nk, Some(g), None);
            }
        }
        let gk = v8::String::new(sc, name).unwrap();
        let _ =
            global.define_own_property(sc, gk.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
        Some(ctor)
    }

    if let Some(ev_ctor) = build_ev(
        scope,
        global,
        es_slot,
        "SpeechSynthesisEvent",
        ev_proto,
        ev_parent,
        false,
    ) {
        if let Some(err_proto) = proto_of(scope, global, "SpeechSynthesisErrorEvent") {
            let _ = build_ev(
                scope,
                global,
                es_slot,
                "SpeechSynthesisErrorEvent",
                err_proto,
                ev_ctor,
                true,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 5. pi_attrs.js (ProcessingInstruction Chrome 157 pseudo-attributes)
// ---------------------------------------------------------------------------

fn pi_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn pi_unescape(s: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"&(?:quot|amp|lt|gt|apos);").unwrap());
    re.replace_all(s, |caps: &regex::Captures<'_>| -> &'static str {
        match &caps[0] {
            "&quot;" => "\"",
            "&amp;" => "&",
            "&lt;" => "<",
            "&gt;" => ">",
            "&apos;" => "'",
            _ => "",
        }
    })
    .into_owned()
}

fn pi_pairs(data: &str) -> Vec<(String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"([^\s=]+)\s*=\s*"([^"]*)""#).unwrap());
    re.captures_iter(data)
        .map(|c| (c[1].to_string(), pi_unescape(&c[2])))
        .collect()
}

fn pi_read_data(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Object>) -> String {
    let dk = istr(scope, b"data");
    this.get(scope, dk.into())
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn pi_write_pairs(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    list: &[(String, String)],
) {
    let serialized = list
        .iter()
        .map(|(n, v)| format!("{n}=\"{}\"", pi_escape(v)))
        .collect::<Vec<_>>()
        .join(" ");
    let dk = istr(scope, b"data");
    let Some(sv) = v8::String::new(scope, &serialized) else {
        let msg = istr(scope, b"Invalid string length");
        let err = v8::Exception::range_error(scope, msg);
        scope.throw_exception(err);
        return;
    };
    this.set(scope, dk.into(), sv.into());
}

fn pi_check(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Object>) -> bool {
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(scope, global, this.into(), "ProcessingInstruction") {
        illegal(scope);
        return false;
    }
    true
}

webidl_cb!(fn cb_pi_get_attr(scope, args, mut rv) {
    let this = args.this();
    if !pi_check(scope, this)
        || !require_args(scope, &args, 1, "getAttribute", "ProcessingInstruction")
    {
        return;
    }
    let Some(ns) = args.get(0).to_string(scope) else {
        return;
    };
    let key = ns.to_rust_string_lossy(scope);
    let data = pi_read_data(scope, this);
if let Some((_, val)) = pi_pairs(&data).into_iter().find(|(n, _)| n == &key) {
        let s = v8::String::new(scope, &val).unwrap();
        rv.set(s.into());
    } else {
        rv.set(v8::null(scope).into());
    }
});

webidl_cb!(fn cb_pi_get_attr_names(scope, args, mut rv) {
    let this = args.this();
    if !pi_check(scope, this) {
        return;
    }
    let data = pi_read_data(scope, this);
    let list = pi_pairs(&data);
    let arr = v8::Array::new(scope, list.len() as i32);
    for (i, (n, _)) in list.into_iter().enumerate() {
        let s = v8::String::new(scope, &n).unwrap();
        arr.set_index(scope, i as u32, s.into());
    }
    rv.set(arr.into());
});

webidl_cb!(fn cb_pi_has_attr(scope, args, mut rv) {
    let this = args.this();
    if !pi_check(scope, this)
        || !require_args(scope, &args, 1, "hasAttribute", "ProcessingInstruction")
    {
        return;
    }
    let Some(ns) = args.get(0).to_string(scope) else {
        return;
    };
    let key = ns.to_rust_string_lossy(scope);
    let data = pi_read_data(scope, this);
    let hit = pi_pairs(&data).iter().any(|(n, _)| n == &key);
    rv.set(v8::Boolean::new(scope, hit).into());
});

webidl_cb!(fn cb_pi_has_attrs(scope, args, mut rv) {
    let this = args.this();
    if !pi_check(scope, this) {
        return;
    }
    let data = pi_read_data(scope, this);
    let hit = !pi_pairs(&data).is_empty();
    rv.set(v8::Boolean::new(scope, hit).into());
});

webidl_cb!(fn cb_pi_remove_attr(scope, args) {
    let this = args.this();
    if !pi_check(scope, this)
        || !require_args(scope, &args, 1, "removeAttribute", "ProcessingInstruction")
    {
        return;
    }
    let Some(ns) = args.get(0).to_string(scope) else {
        return;
    };
    let key = ns.to_rust_string_lossy(scope);
    let data = pi_read_data(scope, this);
    let list: Vec<_> = pi_pairs(&data)
        .into_iter()
        .filter(|(n, _)| n != &key)
        .collect();
    pi_write_pairs(scope, this, &list);
});

webidl_cb!(fn cb_pi_set_attr(scope, args) {
    let this = args.this();
    if !pi_check(scope, this)
        || !require_args(scope, &args, 2, "setAttribute", "ProcessingInstruction")
    {
        return;
    }
    let Some(ns) = args.get(0).to_string(scope) else {
        return;
    };
    let Some(vs) = args.get(1).to_string(scope) else {
        return;
    };
    let key = ns.to_rust_string_lossy(scope);
    let val = vs.to_rust_string_lossy(scope);
    let data = pi_read_data(scope, this);
    let mut list = pi_pairs(&data);
    if let Some(item) = list.iter_mut().find(|(n, _)| n == &key) {
        item.1 = val;
    } else {
        list.push((key, val));
    }
    pi_write_pairs(scope, this, &list);
});

webidl_cb!(fn cb_pi_toggle_attr(scope, args) {
    let this = args.this();
    if !pi_check(scope, this)
        || !require_args(scope, &args, 1, "toggleAttribute", "ProcessingInstruction")
    {
        return;
    }
    let Some(ns) = args.get(0).to_string(scope) else {
        return;
    };
    let key = ns.to_rust_string_lossy(scope);
    let data = pi_read_data(scope, this);
    let mut list = pi_pairs(&data);
    let pos = list.iter().position(|(n, _)| n == &key);
    let on = if args.length() > 1 {
        args.get(1).boolean_value(scope)
    } else {
        pos.is_none()
    };
    if on {
        if pos.is_none() {
            list.push((key, String::new()));
        }
    } else if let Some(i) = pos {
        list.remove(i);
    }
    pi_write_pairs(scope, this, &list);
});

pub fn install_pi_attrs(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(p) = proto_of(scope, global, "ProcessingInstruction") else {
        return;
    };
    def_method_if_missing(scope, p, "getAttribute", 1, cb_pi_get_attr, None);
    def_method_if_missing(scope, p, "getAttributeNames", 0, cb_pi_get_attr_names, None);
    def_method_if_missing(scope, p, "hasAttribute", 1, cb_pi_has_attr, None);
    def_method_if_missing(scope, p, "hasAttributes", 0, cb_pi_has_attrs, None);
    def_method_if_missing(scope, p, "removeAttribute", 1, cb_pi_remove_attr, None);
    def_method_if_missing(scope, p, "setAttribute", 2, cb_pi_set_attr, None);
    def_method_if_missing(scope, p, "toggleAttribute", 1, cb_pi_toggle_attr, None);
    seat_proto_order(
        scope,
        p,
        &[
            "target",
            "sheet",
            "getAttribute",
            "getAttributeNames",
            "hasAttribute",
            "hasAttributes",
            "removeAttribute",
            "setAttribute",
            "toggleAttribute",
            "constructor",
        ],
    );
}
