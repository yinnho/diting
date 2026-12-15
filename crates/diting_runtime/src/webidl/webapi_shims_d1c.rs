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
    obj_create_proto, proto_of, read_patch_slot, require_args, seat_proto_order,
};
use super::value_families::{is_instance_of_global, reflect_construct};
use regex::Regex;
use std::sync::OnceLock;
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn webapi_shims_d1c_external_refs() -> [RawCb; 19] {
    [
        cb_cookie_gate,
        cb_crypto_get_random_values,
        cb_crypto_random_uuid,
        cb_tag_wrapper_ctor,
        cb_math_el_class,
        cb_math_el_ctor,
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

unsafe extern "C" fn cb_d1c_unused(_info: *const FunctionCallbackInfo) {}

// ---------------------------------------------------------------------------
// 1. cookie_gate.js
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_cookie_gate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let setting = args.get(0).boolean_value(scope);
    let global = scope.get_current_context().global(scope);
    let ok = {
        v8::tc_scope!(let tc, scope);
        let dpk = v8::String::new(tc, "_domParse").unwrap();
        let cmd = v8::String::new(tc, "document_url").unwrap();
        let raw_url = global
            .get(tc, dpk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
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
}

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
    let ck = v8::String::new(scope, "crypto").unwrap();
    if global
        .get(scope, ck.into())
        .is_some_and(|c| c.strict_equals(this_v))
    {
        return true;
    }
    let msg = v8::String::new(scope, "Illegal invocation").unwrap();
    let err = v8::Exception::type_error(scope, msg);
    scope.throw_exception(err);
    false
}

unsafe extern "C" fn cb_crypto_get_random_values(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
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
    let ok = v8::String::new(scope, "_OPS").unwrap();
    let rk = v8::String::new(scope, "op_random_bytes").unwrap();
    let Some(ops) = global
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(rf) = ops
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let len_v = v8::Integer::new_from_unsigned(scope, byte_len as u32);
    let Some(bytes_v) = rf.call(scope, ops.into(), &[len_v.into()]) else {
        return;
    };
    let uk = v8::String::new(scope, "Uint8Array").unwrap();
    let bk = v8::String::new(scope, "buffer").unwrap();
    let bok = v8::String::new(scope, "byteOffset").unwrap();
    let blk = v8::String::new(scope, "byteLength").unwrap();
    let sk = v8::String::new(scope, "set").unwrap();
    let view_obj: Local<v8::Object> = view.into();
    if let (Some(u8c), Some(buf), Some(bo), Some(bl)) = (
        global
            .get(scope, uk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        view_obj.get(scope, bk.into()),
        view_obj.get(scope, bok.into()),
        view_obj.get(scope, blk.into()),
    ) {
        if let Some(u8v) = u8c.new_instance(scope, &[buf, bo, bl]) {
            if let Some(sf) = u8v
                .get(scope, sk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = sf.call(scope, u8v.into(), &[bytes_v]);
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(arr_val);
}

unsafe extern "C" fn cb_crypto_random_uuid(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if !check_crypto_receiver(scope, global, args.this().into()) {
        return;
    }
    let ok = v8::String::new(scope, "_OPS").unwrap();
    let rk = v8::String::new(scope, "op_random_bytes").unwrap();
    let Some(ops) = global
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(rf) = ops
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let sixteen = v8::Integer::new(scope, 16);
    let Some(bytes_v) = rf.call(scope, ops.into(), &[sixteen.into()]) else {
        return;
    };
    let Ok(bytes_obj) = Local::<v8::Object>::try_from(bytes_v) else {
        return;
    };
    let mut b = [0u8; 16];
    for (i, slot) in b.iter_mut().enumerate() {
        *slot = bytes_obj
            .get_index(scope, i as u32)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0) as u8;
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let uuid = format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    );
    let s = v8::String::new(scope, &uuid).unwrap();
    ReturnValue::from_function_callback_info(info).set(s.into());
}

pub fn install_crypto_fallback(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let ck = v8::String::new(scope, "crypto").unwrap();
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
        let k = v8::String::new(scope, "getRandomValues").unwrap();
        obj.set(scope, k.into(), f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_crypto_random_uuid, "randomUUID", 0, None) {
        let k = v8::String::new(scope, "randomUUID").unwrap();
        obj.set(scope, k.into(), f.into());
    }
    global.set(scope, ck.into(), obj.into());
}

// ---------------------------------------------------------------------------
// 3. svg_tags.js
// ---------------------------------------------------------------------------

// data: 0 = SVGElement, 1 = HTMLElement
unsafe extern "C" fn cb_tag_wrapper_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let mint_k = v8::String::new(scope, "__diting_ctorMint").unwrap();
    let mint = global.get(scope, mint_k.into());
    if args.is_construct_call()
        && args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number()
    {
        // O(1) internal minted path (identical to `cb_html_sub_ctor` /
        // `cb_svg_element_ctor`): immune to user-land `window.HTMLElement`
        // monkey-patching (e.g. `@webcomponents/custom-elements-es5-adapter`)
        // and avoids V8 derived-map WeakFixedArray growth.
        let this = args.this();
        super::htmlelem_core_d2::def_own_hidden(scope, this, "_nid", args.get(1));
        return;
    }
    let parent = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "SVGElement"
    } else {
        "HTMLElement"
    };
    let mut argv = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        argv.push(args.get(i));
    }
    let nt = args.new_target();
    let dn_k = v8::String::new(scope, "__diting_domNative").unwrap();
    let pk = v8::String::new(scope, parent).unwrap();
    let native_parent = global
        .get(scope, dn_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|dn| dn.get(scope, pk.into()))
        .filter(|v| v.is_function());
    if let Some(target_fn) = native_parent {
        let rk = v8::String::new(scope, "Reflect").unwrap();
        let ck = v8::String::new(scope, "construct").unwrap();
        if let Some(refl) = global
            .get(scope, rk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(c_fn) = refl
                .get(scope, ck.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let js_args = v8::Array::new(scope, argv.len() as i32);
                for (i, v) in argv.iter().enumerate() {
                    js_args.set_index(scope, i as u32, *v);
                }
                if let Some(el) = c_fn.call(scope, refl.into(), &[target_fn, js_args.into(), nt]) {
                    ReturnValue::from_function_callback_info(info).set(el);
                }
                return;
            }
        }
    }
    if let Some(el) = reflect_construct(scope, global, parent, &argv, nt) {
        ReturnValue::from_function_callback_info(info).set(el);
    }
}

unsafe extern "C" fn cb_math_el_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let mint_k = v8::String::new(scope, "__diting_ctorMint").unwrap();
    let mint = global.get(scope, mint_k.into());
    if args.is_construct_call()
        && args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number()
    {
        let this = args.this();
        super::htmlelem_core_d2::def_own_hidden(scope, this, "_nid", args.get(1));
        return;
    }
    let mut argv = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        argv.push(args.get(i));
    }
    let nt = args.new_target();
    let Some(el_v) = reflect_construct(scope, global, "Element", &argv, nt) else {
        return;
    };
    if let Ok(el) = Local::<v8::Object>::try_from(el_v) {
        v8::tc_scope!(let tc, scope);
        let sk = v8::String::new(tc, "_style").unwrap();
        let existing = el
            .get(tc, sk.into())
            .unwrap_or_else(|| v8::undefined(tc).into());
        let _ = el.define_own_property(tc, sk.into(), existing, PropertyAttribute::DONT_ENUM);
        if tc.has_caught() {
            tc.reset();
        }
    }
    ReturnValue::from_function_callback_info(info).set(el_v);
}

unsafe extern "C" fn cb_math_el_class(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let cell_slot = args.data().int32_value(scope).unwrap_or(-1);
    let cell = read_patch_slot(scope, global, cell_slot)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(c) = cell {
        if let Some(cached) = c.get_index(scope, 0) {
            if cached.is_function() {
                rv.set(cached);
                return;
            }
        }
    }
    let mk = v8::String::new(scope, "MathMLElement").unwrap();
    let ek = v8::String::new(scope, "Element").unwrap();
    let m_proto = proto_of(scope, global, "MathMLElement");
    let el_ctor = global.get(scope, ek.into());
    if m_proto.is_none()
        || !global
            .get(scope, mk.into())
            .map(|v| v.is_function())
            .unwrap_or(false)
    {
        if let Some(ec) = el_ctor {
            rv.set(ec);
        }
        return;
    }
    if let Some(w) = make_ctor(scope, cb_math_el_ctor, "", 1, None) {
        let pk = v8::String::new(scope, "prototype").unwrap();
        w.set(scope, pk.into(), m_proto.unwrap().into());
        if let Some(c) = cell {
            c.set_index(scope, 0, w.into());
        }
        rv.set(w.into());
    }
}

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
    base_code: i32,
    entries: &[(&str, &str)],
) {
    let mk = v8::String::new(scope, map_name).unwrap();
    let bk = v8::String::new(scope, base_name).unwrap();
    let Some(map) = global
        .get(scope, mk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if !global
        .get(scope, bk.into())
        .map(|v| v.is_function())
        .unwrap_or(false)
    {
        return;
    }
    let gk = v8::String::new(scope, "get").unwrap();
    let sk = v8::String::new(scope, "set").unwrap();
    let pk = v8::String::new(scope, "prototype").unwrap();
    let Some(map_get) = map
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(map_set) = map
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    for &(tag, iface) in entries {
        let Some(c_proto) = proto_of(scope, global, iface) else {
            continue;
        };
        let ts = v8::String::new(scope, tag).unwrap();
        if let Some(existing) = map_get
            .call(scope, map.into(), &[ts.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if existing
                .get(scope, pk.into())
                .map(|p| p.strict_equals(c_proto.into()))
                .unwrap_or(false)
            {
                continue;
            }
        }
        let d = v8::Integer::new(scope, base_code);
        if let Some(w) = make_ctor(scope, cb_tag_wrapper_ctor, "", 1, Some(d.into())) {
            w.set(scope, pk.into(), c_proto.into());
            let _ = map_set.call(scope, map.into(), &[ts.into(), w.into()]);
        }
    }
}

pub fn install_svg_tags(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    wire_tag_map(
        scope,
        global,
        "__diting_svgTagMap",
        "SVGElement",
        0,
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
        1,
        HTML_TAG_WIRING,
    );
}

// ---------------------------------------------------------------------------
// 4. speech_gaps.js
// ---------------------------------------------------------------------------

const VOICE_KEYS: [&str; 5] = ["voiceURI", "name", "lang", "localService", "default"];

unsafe extern "C" fn cb_speech_voice_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let wm_slot = packed >> 3;
    let key_idx = (packed & 0x7) as usize;
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let this = args.this();
    let Some(rec) =
        wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(&key) = VOICE_KEYS.get(key_idx) else {
        return;
    };
    let kk = v8::String::new(scope, key).unwrap();
    if let Some(v) = rec.get(scope, kk.into()) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

unsafe extern "C" fn cb_make_speech_voice(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let Some(pair) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(vp) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(wm) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
    let k0 = v8::String::new(scope, "voiceURI").unwrap();
    let k1 = v8::String::new(scope, "name").unwrap();
    let k2 = v8::String::new(scope, "lang").unwrap();
    let k3 = v8::String::new(scope, "localService").unwrap();
    let k4 = v8::String::new(scope, "default").unwrap();
    rec.set(scope, k0.into(), name);
    rec.set(scope, k1.into(), name);
    rec.set(scope, k2.into(), lang);
    rec.set(scope, k3.into(), local.into());
    rec.set(scope, k4.into(), def.into());
    wm_set(scope, wm, v.into(), rec.into());
    ReturnValue::from_function_callback_info(info).set(v.into());
}

unsafe extern "C" fn cb_is_speech_voice(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let o = args.get(0);
    let hit = o.is_object()
        && read_patch_slot(scope, global, wm_slot)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|wm| wm_get(scope, wm, o))
            .map(|v| !v.is_undefined())
            .unwrap_or(false);
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, hit).into());
}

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

unsafe extern "C" fn cb_speech_ev_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
    let Ok(init) = Local::<v8::Object>::try_from(init_v) else {
        fail(
            scope,
            &format!("Failed to construct '{n}': The provided value is not of type '{dict}'."),
        );
        return;
    };
    let uk = v8::String::new(scope, "utterance").unwrap();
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
    let iuk = v8::String::new(scope, "__diting_isUtterance").unwrap();
    if let Some(iuf) = global
        .get(scope, iuk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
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
        let ek = v8::String::new(scope, "error").unwrap();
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
    let cik = v8::String::new(scope, "charIndex").unwrap();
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
    let clk = v8::String::new(scope, "charLength").unwrap();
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
    let etk = v8::String::new(scope, "elapsedTime").unwrap();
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
    let nk = v8::String::new(scope, "name").unwrap();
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
    let ek = v8::String::new(scope, "error").unwrap();
    rec.set(scope, cik.into(), civ.into());
    rec.set(scope, clk.into(), clv.into());
    rec.set(scope, etk.into(), etv.into());
    rec.set(scope, nk.into(), name_s.into());
    rec.set(scope, ek.into(), err_val);
    if let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        wm_set(scope, wm, ev_inst, rec.into());
    }
    ReturnValue::from_function_callback_info(info).set(ev_inst);
}

unsafe extern "C" fn cb_speech_ev_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let wm_slot = packed >> 3;
    let key_idx = (packed & 0x7) as usize;
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(rec) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(&key) = SPEECH_EV_KEYS.get(key_idx) else {
        return;
    };
    let kk = v8::String::new(scope, key).unwrap();
    if let Some(v) = rec.get(scope, kk.into()) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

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
                let k = v8::String::new(scope, "__diting_speechVoice").unwrap();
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
                let k = v8::String::new(scope, "__diting_isSpeechVoice").unwrap();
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
    let ek = v8::String::new(scope, "Event").unwrap();
    let Some(ev_parent) = global
        .get(scope, ek.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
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
        let pk = v8::String::new(sc, "prototype").unwrap();
        let ck = v8::String::new(sc, "constructor").unwrap();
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
    let dk = v8::String::new(scope, "data").unwrap();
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
    let dk = v8::String::new(scope, "data").unwrap();
    let Some(sv) = v8::String::new(scope, &serialized) else {
        let msg = v8::String::new(scope, "Invalid string length").unwrap();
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

unsafe extern "C" fn cb_pi_get_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some((_, val)) = pi_pairs(&data).into_iter().find(|(n, _)| n == &key) {
        let s = v8::String::new(scope, &val).unwrap();
        rv.set(s.into());
    } else {
        rv.set(v8::null(scope).into());
    }
}

unsafe extern "C" fn cb_pi_get_attr_names(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
    ReturnValue::from_function_callback_info(info).set(arr.into());
}

unsafe extern "C" fn cb_pi_has_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, hit).into());
}

unsafe extern "C" fn cb_pi_has_attrs(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !pi_check(scope, this) {
        return;
    }
    let data = pi_read_data(scope, this);
    let hit = !pi_pairs(&data).is_empty();
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, hit).into());
}

unsafe extern "C" fn cb_pi_remove_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
}

unsafe extern "C" fn cb_pi_set_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
}

unsafe extern "C" fn cb_pi_toggle_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
}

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
