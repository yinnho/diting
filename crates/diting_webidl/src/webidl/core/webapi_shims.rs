//! Native Rust implementations of 7 WebAPI / SVG / Speech / PI JS files:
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
use super::v8_util::{
    as_fn, as_obj, istr, priv_get, priv_get_obj, priv_set, read_slot_arr, read_slot_obj, webidl_cb,
};
use crate::webidl::core::v8_helpers::{def_hidden_fn, priv_set_fn, rv_opt, set_istr};
use crate::webidl::core::v8_util::priv_get_fn;
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::window::tail_chrome157::make_ctor;
use crate::webidl::window::tail_dom_canvas::{
    alloc_patch_slot, def_method_if_missing, define_accessor, obj_create_proto, proto_of,
    require_args, seat_proto_order,
};

const PRIV_SPEECH_VOICE: &[u8] = b"diting#speech_voice";
const PRIV_SPEECH_EV: &[u8] = b"diting#speech_ev";
use super::value_families::{is_instance_of_global, reflect_construct};
use regex::Regex;
use std::sync::OnceLock;
use v8::{Local, Name, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_cookie_gate, cb_crypto_get_random_values, cb_crypto_random_uuid, cb_math_el_class,
    cb_speech_voice_get, cb_make_speech_voice, cb_is_speech_voice, cb_speech_ev_ctor,
    cb_speech_ev_get, cb_pi_get_attr, cb_pi_get_attr_names, cb_pi_has_attr, cb_pi_has_attrs,
    cb_pi_remove_attr, cb_pi_set_attr, cb_pi_toggle_attr,
);

// ---------------------------------------------------------------------------
// 1. cookie_gate.js
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_cookie_gate(scope, args) {
    let setting = args.get(0).boolean_value(scope);
    let ok = crate::document::document_url(scope)
        .and_then(|u| url::Url::parse(&u).ok())
        .is_some_and(|u| matches!(u.scheme(), "http" | "https"));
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
    def_hidden_fn(scope, global, "__cookieGate", 1, cb_cookie_gate);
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

webidl_cb!(fn cb_crypto_get_random_values(scope, global, args, mut rv) -> Option<()> {
    if !check_crypto_receiver(scope, global, args.this().into()) {
        return None;
    }
    if args.length() < 1 {
        let msg = v8::String::new(
            scope,
            "Failed to execute 'getRandomValues' on 'Crypto': 1 argument required, but only 0 present.",
        )
        .unwrap();
        let err = v8::Exception::type_error(scope, msg);
        scope.throw_exception(err);
        return None;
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
        return None;
    }
    let Ok(view) = Local::<v8::ArrayBufferView>::try_from(arr_val) else {
        return None;
    };
    let byte_len = view.byte_length();
    if byte_len > 65536 {
        throw_dom_exception(
            scope,
            "The requested length exceeds 65536 bytes",
            "QuotaExceededError",
        );
        return None;
    }
    if byte_len > 0 {
        if let Some(ab) = view.buffer(scope) {
            let off = view.byte_offset();
            let store = ab.get_backing_store();
            if off.checked_add(byte_len).is_some_and(|end| end <= store.len()) {
                if byte_len <= 1024 {
                    let mut stack = [0u8; 1024];
                    if getrandom::fill(&mut stack[..byte_len]).is_err() {
                        throw_dom_exception(
                            scope,
                            "Failed to generate cryptographically secure random bytes",
                            "OperationError",
                        );
                        return None;
                    }
                    for (dst, &src) in store[off..off + byte_len].iter().zip(&stack[..byte_len]) {
                        dst.set(src);
                    }
                } else {
                    let mut buf = vec![0u8; byte_len];
                    if getrandom::fill(&mut buf).is_err() {
                        throw_dom_exception(
                            scope,
                            "Failed to generate cryptographically secure random bytes",
                            "OperationError",
                        );
                        return None;
                    }
                    for (dst, &src) in store[off..off + byte_len].iter().zip(&buf) {
                        dst.set(src);
                    }
                }
                rv.set(arr_val);
                return None;
            }
        }
        let rk = istr(scope, b"op_random_bytes");
        let ops = crate::webidl::core::v8_util::ops_obj(scope, global)?;
        let rf = ops.get(scope, rk.into()).and_then(as_fn)?;
        let len_v = v8::Integer::new_from_unsigned(scope, byte_len as u32);
        let bytes_v = rf.call(scope, ops.into(), &[len_v.into()])?;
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
        ) && let Some(u8v) = u8c.new_instance(scope, &[buf, bo, bl])
            && let Some(sf) = u8v.get(scope, sk.into()).and_then(as_fn)
        {
            let _ = sf.call(scope, u8v.into(), &[bytes_v]);
        }
    }
    rv.set(arr_val);
});

webidl_cb!(fn cb_crypto_random_uuid(scope, global, args, mut rv) -> Option<()> {
    if !check_crypto_receiver(scope, global, args.this().into()) {
        return None;
    }
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        throw_dom_exception(
            scope,
            "Failed to generate cryptographically secure random bytes",
            "OperationError",
        );
        return None;
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 36];
    let mut di = 0usize;
    for (si, &byte) in b.iter().enumerate() {
        if matches!(si, 4 | 6 | 8 | 10) {
            out[di] = b'-';
            di += 1;
        }
        out[di] = HEX[(byte >> 4) as usize];
        out[di + 1] = HEX[(byte & 0x0f) as usize];
        di += 2;
    }
    let s = v8::String::new_from_one_byte(scope, &out, v8::NewStringType::Normal)?;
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
        set_istr(scope, obj, b"randomUUID", f.into());
    }
    global.set(scope, ck.into(), obj.into());
}

// ---------------------------------------------------------------------------
// 3. svg_tags.js
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_math_el_class(scope, global, args, mut rv) {
    let cell_slot = args.data().int32_value(scope).unwrap_or(-1);
    let cell = read_slot_arr(scope, global, cell_slot);
if let Some(c) = cell
        && let Some(cached) = c.get_index(scope, 0)
            && cached.is_function() {
                rv.set(cached);
                return;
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
    rv_opt(&mut rv, global.get(scope, ek.into()));
});

#[rustfmt::skip]
const SVG_TAG_WIRING: &[(&str, &str)] = &[
    ("animateMotion", "SVGAnimateMotionElement"),
    ("animateTransform", "SVGAnimateTransformElement"), ("feBlend", "SVGFEBlendElement"),
    ("feColorMatrix", "SVGFEColorMatrixElement"),
    ("feComponentTransfer", "SVGFEComponentTransferElement"),
    ("feComposite", "SVGFECompositeElement"),
    ("feConvolveMatrix", "SVGFEConvolveMatrixElement"),
    ("feDiffuseLighting", "SVGFEDiffuseLightingElement"),
    ("feDisplacementMap", "SVGFEDisplacementMapElement"),
    ("feDistantLight", "SVGFEDistantLightElement"), ("feFlood", "SVGFEFloodElement"),
    ("feFuncA", "SVGFEFuncAElement"), ("feFuncB", "SVGFEFuncBElement"),
    ("feFuncG", "SVGFEFuncGElement"), ("feFuncR", "SVGFEFuncRElement"),
    ("feGaussianBlur", "SVGFEGaussianBlurElement"), ("feImage", "SVGFEImageElement"),
    ("feMerge", "SVGFEMergeElement"), ("feMergeNode", "SVGFEMergeNodeElement"),
    ("feMorphology", "SVGFEMorphologyElement"), ("feOffset", "SVGFEOffsetElement"),
    ("fePointLight", "SVGFEPointLightElement"),
    ("feSpecularLighting", "SVGFESpecularLightingElement"),
    ("feSpotLight", "SVGFESpotLightElement"), ("feTile", "SVGFETileElement"),
    ("feTurbulence", "SVGFETurbulenceElement"), ("filter", "SVGFilterElement"),
    ("mask", "SVGMaskElement"), ("metadata", "SVGMetadataElement"),
    ("mpath", "SVGMPathElement"), ("script", "SVGScriptElement"), ("set", "SVGSetElement"),
    ("textPath", "SVGTextPathElement"), ("view", "SVGViewElement"),
];

#[rustfmt::skip]
const HTML_TAG_WIRING: &[(&str, &str)] = &[
    ("applet", "HTMLUnknownElement"), ("bgsound", "HTMLUnknownElement"),
    ("blink", "HTMLUnknownElement"), ("data", "HTMLDataElement"),
    ("frameset", "HTMLFrameSetElement"), ("image", "HTMLUnknownElement"),
    ("isindex", "HTMLUnknownElement"), ("keygen", "HTMLUnknownElement"),
    ("listing", "HTMLPreElement"), ("menuitem", "HTMLUnknownElement"),
    ("multicol", "HTMLUnknownElement"), ("nextid", "HTMLUnknownElement"),
    ("picture", "HTMLPictureElement"), ("spacer", "HTMLUnknownElement"),
    ("svg", "HTMLUnknownElement"), ("xmp", "HTMLPreElement"),
];

fn wire_tag_map(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    map_priv: &[u8],
    base_name: &str,
    entries: &[(&str, &str)],
) {
    let bk = v8::String::new(scope, base_name).unwrap();
    let Some(map) = priv_get_obj(scope, global, map_priv) else {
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
            && existing
                .get(scope, pk.into())
                .map(|p| p.strict_equals(c_proto.into()))
                .unwrap_or(false)
        {
            continue;
        }
        let _ = map_set.call(scope, map.into(), &[ts.into(), c_ctor.into()]);
    }
}

pub fn install_svg_tags(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    wire_tag_map(
        scope,
        global,
        b"diting#g:svgTagMap",
        "SVGElement",
        SVG_TAG_WIRING,
    );
    let cell = v8::Array::new(scope, 1);
    let cell_slot = alloc_patch_slot(scope, global, cell.into());
    let csmi = v8::Integer::new(scope, cell_slot);
    if let Some(mf) = make_native_fn(
        scope,
        cb_math_el_class,
        "mathElementClass",
        0,
        Some(csmi.into()),
    ) {
        priv_set(scope, global, b"diting#g:mathElementClass", mf.into());
    }
    wire_tag_map(
        scope,
        global,
        b"diting#g:htmlTagMap",
        "HTMLElement",
        HTML_TAG_WIRING,
    );
}

// ---------------------------------------------------------------------------
// 4. speech_gaps.js
// ---------------------------------------------------------------------------

const VOICE_KEYS: [&str; 5] = ["voiceURI", "name", "lang", "localService", "default"];

webidl_cb!(fn cb_speech_voice_get(scope, args, mut rv) {
    let key_idx = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let Some(rec) = priv_get_obj(scope, args.this(), PRIV_SPEECH_VOICE) else {
        illegal(scope);
        return;
    };
    let Some(&key) = VOICE_KEYS.get(key_idx) else {
        return;
    };
    let kk = v8::String::new(scope, key).unwrap();
    rv_opt(&mut rv, rec.get(scope, kk.into()));
});

webidl_cb!(fn cb_make_speech_voice(scope, global, args, mut rv) -> Option<()> {
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let vp = read_slot_obj(scope, global, idx)?;
    let v = obj_create_proto(scope, vp)?;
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
    priv_set(scope, v, PRIV_SPEECH_VOICE, rec.into());
    rv.set(v.into());
});

webidl_cb!(fn cb_is_speech_voice(scope, args, mut rv) {
    let o = args.get(0);
    let hit = as_obj(o).is_some_and(|obj| priv_get(scope, obj, PRIV_SPEECH_VOICE).is_some());
    rv.set_bool(hit);
});

#[rustfmt::skip]
const SPEECH_ERRS: &[&str] = &[
    "canceled", "interrupted", "audio-busy", "audio-hardware", "network",
    "synthesis-unavailable", "synthesis-failed", "language-unavailable", "voice-unavailable",
    "text-too-long", "invalid-argument", "not-allowed",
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

webidl_cb!(fn cb_speech_ev_ctor(scope, args, mut rv) -> Option<()> {
    let with_error = args.data().int32_value(scope).unwrap_or(0) != 0;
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
        return None;
    }
    if args.length() < 2 {
        fail(
            scope,
            &format!(
                "Failed to construct '{n}': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return None;
    }
    let init_v = args.get(1);
    let Some(init) = as_obj(init_v) else {
        fail(
            scope,
            &format!("Failed to construct '{n}': The provided value is not of type '{dict}'."),
        );
        return None;
    };
    let uk = istr(scope, b"utterance");
    let utt = init.get(scope, uk.into())?;
    if utt.is_undefined() {
        fail(
            scope,
            &format!(
                "Failed to construct '{n}': Failed to read the 'utterance' property from '{dict}': Required member is undefined."
            ),
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(iuf) = priv_get_fn(scope, global, b"diting#g:isUtterance")
        && !iuf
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
            return None;
        }
    let err_val: Local<v8::Value> = if with_error {
        let ek = istr(scope, b"error");
        let ev = init.get(scope, ek.into())?;
        if ev.is_undefined() {
            fail(
                scope,
                &format!(
                    "Failed to construct '{n}': Failed to read the 'error' property from '{dict}': Required member is undefined."
                ),
            );
            return None;
        }
        let es = ev.to_string(scope)?;
        let estr = es.to_rust_string_lossy(scope);
        if !SPEECH_ERRS.contains(&estr.as_str()) {
            fail(
                scope,
                &format!(
                    "Failed to construct '{n}': Failed to read the 'error' property from '{dict}': The provided value '{estr}' is not a valid enum value of type SpeechSynthesisErrorCode."
                ),
            );
            return None;
        }
        es.into()
    } else {
        v8::undefined(scope).into()
    };
    let nt = args.new_target();
    let ev_inst = reflect_construct(scope, global, "Event", &[args.get(0), init_v], nt)?;
    let cik = istr(scope, b"charIndex");
    let ci_v = init
        .get(scope, cik.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let char_index = if ci_v.is_undefined() {
        0
    } else {

        speech_ulong(scope, ci_v, "charIndex", dict, n)?
    };
    let clk = istr(scope, b"charLength");
    let cl_v = init
        .get(scope, clk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let char_length = if cl_v.is_undefined() {
        0
    } else {

        speech_ulong(scope, cl_v, "charLength", dict, n)?
    };
    let etk = istr(scope, b"elapsedTime");
    let et_v = init
        .get(scope, etk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let elapsed: f64 = if et_v.is_undefined() {
        0.0
    } else {
        let num = et_v.number_value(scope)?;
        f64::from(num as f32)
    };
    let nk = istr(scope, b"name");
    let nm_v = init
        .get(scope, nk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let name_s = if nm_v.is_undefined() {
        v8::String::empty(scope)
    } else {
        nm_v.to_string(scope)?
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
    if let Some(ev_obj) = as_obj(ev_inst) {
        priv_set(scope, ev_obj, PRIV_SPEECH_EV, rec.into());
    }
    rv.set(ev_inst);
});

webidl_cb!(fn cb_speech_ev_get(scope, args, mut rv) {
    let key_idx = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let Some(rec) = priv_get_obj(scope, args.this(), PRIV_SPEECH_EV) else {
        illegal(scope);
        return;
    };
    let Some(&key) = SPEECH_EV_KEYS.get(key_idx) else {
        return;
    };
    let kk = v8::String::new(scope, key).unwrap();
    rv_opt(&mut rv, rec.get(scope, kk.into()));
});

pub fn install_speech_gaps(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    // 1. SpeechSynthesisVoice
    if let Some(vp) = proto_of(scope, global, "SpeechSynthesisVoice") {
        for (i, key) in VOICE_KEYS.iter().enumerate() {
            let d = v8::Integer::new(scope, i as i32);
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
        let vp_slot = alloc_patch_slot(scope, global, vp.into());
        let psmi = v8::Integer::new(scope, vp_slot);
        if let Some(mf) = make_native_fn(
            scope,
            cb_make_speech_voice,
            "speechVoice",
            4,
            Some(psmi.into()),
        ) {
            priv_set(scope, global, b"diting#g:speechVoice", mf.into());
        }
        priv_set_fn(
            scope,
            global,
            b"diting#g:isSpeechVoice",
            "isSpeechVoice",
            1,
            cb_is_speech_voice,
        );
    }

    // 2. SpeechSynthesisEvent / SpeechSynthesisErrorEvent
    let ek = istr(scope, b"Event");
    let Some(ev_parent) = global.get(scope, ek.into()).and_then(as_fn) else {
        return;
    };
    let Some(ev_proto) = proto_of(scope, global, "SpeechSynthesisEvent") else {
        return;
    };

    fn build_ev<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        global: Local<v8::Object>,
        name: &str,
        proto: Local<v8::Object>,
        parent: Local<v8::Function>,
        with_err: bool,
    ) -> Option<Local<'s, v8::Function>> {
        let d = v8::Integer::new(sc, i32::from(with_err));
        let ctor = make_ctor(sc, cb_speech_ev_ctor, name, 2, Some(d.into()))?;
        let pk = istr(sc, b"prototype");
        let ck = istr(sc, b"constructor");
        ctor.set(sc, pk.into(), proto.into());
        let _ = proto.define_own_property(sc, ck.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
        let _ = ctor.set_prototype(sc, parent.into());
        let indices: &[usize] = if with_err { &[5] } else { &[0, 1, 2, 3, 4] };
        for &i in indices {
            let key = SPEECH_EV_KEYS[i];
            let gd = v8::Integer::new(sc, i as i32);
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
        "SpeechSynthesisEvent",
        ev_proto,
        ev_parent,
        false,
    ) && let Some(err_proto) = proto_of(scope, global, "SpeechSynthesisErrorEvent")
    {
        let _ = build_ev(
            scope,
            global,
            "SpeechSynthesisErrorEvent",
            err_proto,
            ev_ctor,
            true,
        );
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

webidl_cb!(fn cb_pi_get_attr(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    if !pi_check(scope, this)
        || !require_args(scope, &args, 1, "getAttribute", "ProcessingInstruction")
    {
        return None;
    }
    let ns = args.get(0).to_string(scope)?;
    let key = ns.to_rust_string_lossy(scope);
    let data = pi_read_data(scope, this);
if let Some((_, val)) = pi_pairs(&data).into_iter().find(|(n, _)| n == &key) {
        let s = v8::String::new(scope, &val).unwrap();
        rv.set(s.into());
    } else {
        rv.set_null();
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

webidl_cb!(fn cb_pi_has_attr(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    if !pi_check(scope, this)
        || !require_args(scope, &args, 1, "hasAttribute", "ProcessingInstruction")
    {
        return None;
    }
    let ns = args.get(0).to_string(scope)?;
    let key = ns.to_rust_string_lossy(scope);
    let data = pi_read_data(scope, this);
    let hit = pi_pairs(&data).iter().any(|(n, _)| n == &key);
    rv.set_bool(hit);
});

webidl_cb!(fn cb_pi_has_attrs(scope, args, mut rv) {
    let this = args.this();
    if !pi_check(scope, this) {
        return;
    }
    let data = pi_read_data(scope, this);
    let hit = !pi_pairs(&data).is_empty();
    rv.set_bool(hit);
});

webidl_cb!(fn cb_pi_remove_attr(scope, args) -> Option<()> {
    let this = args.this();
    if !pi_check(scope, this)
        || !require_args(scope, &args, 1, "removeAttribute", "ProcessingInstruction")
    {
        return None;
    }
    let ns = args.get(0).to_string(scope)?;
    let key = ns.to_rust_string_lossy(scope);
    let data = pi_read_data(scope, this);
    let list: Vec<_> = pi_pairs(&data)
        .into_iter()
        .filter(|(n, _)| n != &key)
        .collect();
    pi_write_pairs(scope, this, &list);
});

webidl_cb!(fn cb_pi_set_attr(scope, args) -> Option<()> {
    let this = args.this();
    if !pi_check(scope, this)
        || !require_args(scope, &args, 2, "setAttribute", "ProcessingInstruction")
    {
        return None;
    }
    let ns = args.get(0).to_string(scope)?;
    let vs = args.get(1).to_string(scope)?;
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

webidl_cb!(fn cb_pi_toggle_attr(scope, args) -> Option<()> {
    let this = args.this();
    if !pi_check(scope, this)
        || !require_args(scope, &args, 1, "toggleAttribute", "ProcessingInstruction")
    {
        return None;
    }
    let ns = args.get(0).to_string(scope)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use diting_runtime::vm::Vm;

    #[test]
    fn wave21a_crypto_random_uuid_and_get_random_values_native_fast() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            install_crypto_fallback(scope, global);
        });
        // Works with zero `_OPS` / zero `op_random_bytes` round-trip.
        let out = vm
            .eval_string(
                r#"
                (() => {
                    const re = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
                    const seen = new Set();
                    for (let i = 0; i < 64; i++) {
                        const u = crypto.randomUUID();
                        if (!re.test(u)) throw new Error('bad uuid: ' + u);
                        seen.add(u);
                    }
                    if (seen.size !== 64) throw new Error('duplicate uuid');
                    let badRecv = false;
                    try { crypto.randomUUID.call({}); } catch (e) { badRecv = e instanceof TypeError; }
                    if (!badRecv) throw new Error('missing illegal invocation');

                    const buf = new ArrayBuffer(32);
                    const slice = new Uint8Array(buf, 8, 16);
                    const ret = crypto.getRandomValues(slice);
                    if (ret !== slice) throw new Error('getRandomValues return mismatch');
                    const full = new Uint8Array(buf);
                    let headZero = true, tailZero = true, midAny = false;
                    for (let i = 0; i < 8; i++) if (full[i] !== 0) headZero = false;
                    for (let i = 8; i < 24; i++) if (full[i] !== 0) midAny = true;
                    for (let i = 24; i < 32; i++) if (full[i] !== 0) tailZero = false;
                    if (!headZero || !tailZero || !midAny) throw new Error('offset fill mismatch');

                    const big = new Uint32Array(1024);
                    crypto.getRandomValues(big);
                    if (big.every(v => v === 0)) throw new Error('big array all zero');
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(out, "ok");
    }
}
