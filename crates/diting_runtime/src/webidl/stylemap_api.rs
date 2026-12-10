//! Native Rust implementation of CSS Typed OM `StylePropertyMapReadOnly` and
//! `StylePropertyMap` (Phase C3c-4a, replaces `platform/stylemap.impl.js`).
//!
//! All snapshot-time callbacks pass ONLY Smi indices into `.data(...)` (never
//! heap JS objects), keeping V8 152 snapshot serialization safe.

use super::convert::{fail, illegal_invocation as illegal};
use super::finalize::{obj_helpers, ObjHelpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::value_families::{build_iface, build_sub_iface, define_method_on, seal_iface};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

fn set_str(scope: &mut v8::PinScope<'_, '_>, obj: Local<v8::Object>, k: &str, v: &str) {
    let ks = v8::String::new(scope, k).unwrap();
    let vs = v8::String::new(scope, v).unwrap();
    obj.set(scope, ks.into(), vs.into());
}

pub(crate) fn stylemap_external_refs() -> [RawCb; 12] {
    [
        cb_css_val_to_string,
        cb_ro_ctor,
        cb_mp_ctor,
        cb_ro_size,
        cb_ro_get,
        cb_ro_get_all,
        cb_ro_has,
        cb_ro_entries,
        cb_ro_for_each,
        cb_ro_keys,
        cb_ro_values,
        cb_mp_mutate,
    ]
}

// sctx layout (stored in globalThis.__diting_patch_slots):
//   [0] css_val_proto (Object with constructor.name='CSSStyleValue' + toString)
//   [1] val_slots (WeakMap: cssVal -> string)
//   [2] inst_data (WeakMap: mapObj -> { el, map: Map })
//   [3] attr_cache (WeakMap: el -> StylePropertyMap)
//   [4] comp_cache (WeakMap: el -> StylePropertyMapReadOnly)
//   [5] ro_proto (StylePropertyMapReadOnly.prototype)
//   [6] mp_proto (StylePropertyMap.prototype)

fn ctx_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sctx: Local<v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    sctx.get_index(scope, idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn object_create<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let ok = v8::String::new(scope, "Object").unwrap();
    let ck = v8::String::new(scope, "create").unwrap();
    let obj_ctor = Local::<v8::Object>::try_from(global.get(scope, ok.into())?).ok()?;
    let create_fn = Local::<v8::Function>::try_from(obj_ctor.get(scope, ck.into())?).ok()?;
    let v = create_fn.call(scope, obj_ctor.into(), &[proto.into()])?;
    Local::<v8::Object>::try_from(v).ok()
}

fn is_color_prop(prop: &str) -> bool {
    matches!(
        prop,
        "color"
            | "background-color"
            | "fill"
            | "stroke"
            | "flood-color"
            | "lighting-color"
            | "stop-color"
            | "caret-color"
            | "accent-color"
            | "outline-color"
            | "column-rule-color"
            | "text-decoration-color"
            | "text-emphasis-color"
            | "text-fill-color"
            | "text-stroke-color"
    ) || prop.ends_with("-color")
}

fn parse_css_unit_val(s: &str) -> Option<(f64, &'static str)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut has_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
    }
    if !has_digit {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let save = i;
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            i = save;
        }
    }
    let num: f64 = s[..i].parse().ok()?;
    if !num.is_finite() {
        return None;
    }
    let rest = &s[i..];
    if rest.is_empty() {
        return Some((num, "number"));
    }
    if rest == "%" {
        return Some((num, "percent"));
    }
    let unit = match rest.to_ascii_lowercase().as_str() {
        "px" => "px",
        "em" => "em",
        "rem" => "rem",
        "vh" => "vh",
        "vw" => "vw",
        "vmin" => "vmin",
        "vmax" => "vmax",
        "cm" => "cm",
        "mm" => "mm",
        "in" => "in",
        "pt" => "pt",
        "pc" => "pc",
        "q" => "q",
        "ch" => "ch",
        "ex" => "ex",
        "deg" => "deg",
        "rad" => "rad",
        "grad" => "grad",
        "turn" => "turn",
        "s" => "s",
        "ms" => "ms",
        "hz" => "hz",
        "khz" => "khz",
        "dpi" => "dpi",
        "dpcm" => "dpcm",
        "dppx" => "dppx",
        "fr" => "fr",
        _ => return None,
    };
    Some((num, unit))
}

fn is_css_keyword(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() || s.starts_with("--") {
        return false;
    }
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '-' || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn mk_typed_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sctx: Local<v8::Array>,
    prop: Option<&str>,
    s: Local<v8::Value>,
    is_computed: bool,
) -> Option<Local<'s, v8::Value>> {
    if is_computed {
        let raw = s.to_rust_string_lossy(scope);
        let trimmed = raw.trim();
        let prop_lc = prop.map(str::to_ascii_lowercase).unwrap_or_default();
        if !trimmed.is_empty() && !is_color_prop(&prop_lc) {
            let global = scope.get_current_context().global(scope);
            if let Some((num, unit)) = parse_css_unit_val(trimmed) {
                let uk = v8::String::new(scope, "CSSUnitValue").unwrap();
                if let Some(ctor) = global
                    .get(scope, uk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let nv = v8::Number::new(scope, num);
                    let uv = v8::String::new(scope, unit).unwrap();
                    v8::tc_scope!(let tc, scope);
                    if let Some(inst) = ctor.new_instance(tc, &[nv.into(), uv.into()]) {
                        if !tc.has_caught() {
                            return Some(inst.into());
                        }
                        tc.reset();
                    }
                }
            } else if is_css_keyword(trimmed) {
                let kk = v8::String::new(scope, "CSSKeywordValue").unwrap();
                if let Some(ctor) = global
                    .get(scope, kk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let sv = v8::String::new(scope, trimmed).unwrap();
                    v8::tc_scope!(let tc, scope);
                    if let Some(inst) = ctor.new_instance(tc, &[sv.into()]) {
                        if !tc.has_caught() {
                            return Some(inst.into());
                        }
                        tc.reset();
                    }
                }
            }
        }
    }
    let proto = ctx_obj(scope, sctx, 0)?;
    let val_slots = ctx_obj(scope, sctx, 1)?;
    let obj = object_create(scope, proto)?;
    wm_set(scope, val_slots, obj.into(), s);
    Some(obj.into())
}

fn fill_computed_map(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, map: Local<v8::Map>) {
    let global = scope.get_current_context().global(scope);
    let gcs_k = v8::String::new(scope, "getComputedStyle").unwrap();
    let Some(gcs_fn) = global
        .get(scope, gcs_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(cs) = gcs_fn
        .call(scope, global.into(), &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let lk = v8::String::new(scope, "length").unwrap();
    let gpv_k = v8::String::new(scope, "getPropertyValue").unwrap();
    let len = cs
        .get(scope, lk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let gpv_fn = cs
        .get(scope, gpv_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    map.clear();
    for i in 0..len {
        let Some(prop) = cs.get_index(scope, i) else {
            continue;
        };
        let val = gpv_fn
            .and_then(|f| f.call(scope, cs.into(), &[prop]))
            .unwrap_or_else(|| v8::String::empty(scope).into());
        let _ = map.set(scope, prop, val);
    }
}

fn get_computed_prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<v8::Object>,
    prop: Local<v8::String>,
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let gcs_k = v8::String::new(scope, "getComputedStyle").unwrap();
    let gcs_fn = Local::<v8::Function>::try_from(global.get(scope, gcs_k.into())?).ok()?;
    let cs =
        Local::<v8::Object>::try_from(gcs_fn.call(scope, global.into(), &[el.into()])?).ok()?;
    let gpv_k = v8::String::new(scope, "getPropertyValue").unwrap();
    let gpv_fn = Local::<v8::Function>::try_from(cs.get(scope, gpv_k.into())?).ok()?;
    let val = gpv_fn.call(scope, cs.into(), &[prop.into()])?;
    if val.to_rust_string_lossy(scope).is_empty() {
        None
    } else {
        Some(val)
    }
}

fn get_inst_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sctx: Local<v8::Array>,
    this: Local<v8::Value>,
) -> Option<(Option<Local<'s, v8::Object>>, Local<'s, v8::Map>, bool)> {
    let inst_wm = ctx_obj(scope, sctx, 2)?;
    let d = wm_get(scope, inst_wm, this).and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let Some(d) = d else {
        illegal(scope);
        return None;
    };
    let ek = v8::String::new(scope, "el").unwrap();
    let mk = v8::String::new(scope, "map").unwrap();
    let ck = v8::String::new(scope, "computed").unwrap();
    let el = d
        .get(scope, ek.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let map = d
        .get(scope, mk.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())?;
    let is_computed = d
        .get(scope, ck.into())
        .is_some_and(|v| v.boolean_value(scope));
    Some((el, map, is_computed))
}

fn norm_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    map: Local<v8::Map>,
    k: Local<v8::Value>,
) -> Option<Local<'s, v8::String>> {
    let s = k.to_string(scope)?;
    if map.has(scope, s.into()) == Some(true) {
        return Some(s);
    }
    let lower = s.to_rust_string_lossy(scope).to_lowercase();
    v8::String::new(scope, &lower)
}

fn write_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Option<Local<v8::Object>>,
    map: Local<v8::Map>,
) {
    let Some(el) = el else {
        return;
    };
    let arr = map.as_array(scope);
    let len = arr.length();
    let mut parts = Vec::with_capacity((len / 2) as usize);
    let mut i = 0;
    while i + 1 < len {
        let k = arr
            .get_index(scope, i)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let v = arr
            .get_index(scope, i + 1)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        parts.push(format!("{k}: {v};"));
        i += 2;
    }
    let joined = parts.join(" ");
    let sk = v8::String::new(scope, "setAttribute").unwrap();
    if let Some(f) = el
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let a0 = v8::String::new(scope, "style").unwrap();
        let a1 = v8::String::new(scope, &joined).unwrap();
        let _ = f.call(scope, el.into(), &[a0.into(), a1.into()]);
    }
}

fn parse_decls<'s>(scope: &mut v8::PinScope<'s, '_>, text: &str) -> Local<'s, v8::Map> {
    let map = v8::Map::new(scope);
    for part in super::css_rules_parse_d1m::split_css_decls(text) {
        let Some(idx) = part.find(':') else {
            continue;
        };
        let k = part[..idx].trim();
        let v = part[idx + 1..].trim();
        if !k.is_empty() {
            let ks = v8::String::new(scope, &k.to_lowercase()).unwrap();
            let vs = v8::String::new(scope, v).unwrap();
            let _ = map.set(scope, ks.into(), vs.into());
        }
    }
    map
}

pub(crate) fn stylemap_for_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sctx: Local<v8::Array>,
    el: Local<v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let attr_cache = ctx_obj(scope, sctx, 3)?;
    if let Some(m) = wm_get(scope, attr_cache, el.into()) {
        if !m.is_undefined() {
            return Some(m);
        }
    }
    let gk = v8::String::new(scope, "getAttribute").unwrap();
    let style_text = el
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| {
            let ak = v8::String::new(scope, "style").unwrap();
            f.call(scope, el.into(), &[ak.into()])
        })
        .and_then(|v| {
            if v.is_null_or_undefined() {
                None
            } else {
                Some(v.to_rust_string_lossy(scope))
            }
        })
        .unwrap_or_default();
    let map = parse_decls(scope, &style_text);
    let mp_proto = ctx_obj(scope, sctx, 6)?;
    let m = object_create(scope, mp_proto)?;
    let slot = v8::Object::new(scope);
    let ek = v8::String::new(scope, "el").unwrap();
    let mk = v8::String::new(scope, "map").unwrap();
    slot.set(scope, ek.into(), el.into());
    slot.set(scope, mk.into(), map.into());
    let inst_wm = ctx_obj(scope, sctx, 2)?;
    wm_set(scope, inst_wm, m.into(), slot.into());
    wm_set(scope, attr_cache, el.into(), m.into());
    Some(m.into())
}

pub(crate) fn stylemap_computed_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sctx: Local<v8::Array>,
    el: Local<v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let comp_cache = ctx_obj(scope, sctx, 4)?;
    if let Some(m) = wm_get(scope, comp_cache, el.into()) {
        if !m.is_undefined() {
            return Some(m);
        }
    }
    let map = v8::Map::new(scope);
    fill_computed_map(scope, el, map);
    let ro_proto = ctx_obj(scope, sctx, 5)?;
    let m = object_create(scope, ro_proto)?;
    let slot = v8::Object::new(scope);
    let ek = v8::String::new(scope, "el").unwrap();
    let mk = v8::String::new(scope, "map").unwrap();
    let ck = v8::String::new(scope, "computed").unwrap();
    let tv = v8::Boolean::new(scope, true);
    slot.set(scope, ek.into(), el.into());
    slot.set(scope, mk.into(), map.into());
    slot.set(scope, ck.into(), tv.into());
    let inst_wm = ctx_obj(scope, sctx, 2)?;
    wm_set(scope, inst_wm, m.into(), slot.into());
    wm_set(scope, comp_cache, el.into(), m.into());
    Some(m.into())
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_css_val_to_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(sctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(val_slots) = ctx_obj(scope, sctx, 1) else {
        return;
    };
    let v =
        wm_get(scope, val_slots, args.this().into()).unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(s) = v.to_string(scope) {
        ReturnValue::from_function_callback_info(info).set(s.into());
    }
}

unsafe extern "C" fn cb_ro_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    fail(
        scope,
        "Illegal constructor",
        Some("Failed to construct 'StylePropertyMapReadOnly'"),
    );
}

unsafe extern "C" fn cb_mp_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    fail(
        scope,
        "Illegal constructor",
        Some("Failed to construct 'StylePropertyMap'"),
    );
}

unsafe extern "C" fn cb_ro_size(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(sctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some((el, map, is_computed)) = get_inst_data(scope, sctx, args.this().into()) else {
        return;
    };
    if is_computed {
        if let Some(el_obj) = el {
            fill_computed_map(scope, el_obj, map);
        }
    }
    ReturnValue::from_function_callback_info(info)
        .set(v8::Integer::new_from_unsigned(scope, map.size() as u32).into());
}

unsafe extern "C" fn cb_ro_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(sctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some((el, map, is_computed)) = get_inst_data(scope, sctx, args.this().into()) else {
        return;
    };
    let Some(k) = norm_key(scope, map, args.get(0)) else {
        return;
    };
    let k_str = k.to_rust_string_lossy(scope);
    let val = if is_computed {
        el.and_then(|el_obj| get_computed_prop(scope, el_obj, k))
            .or_else(|| map.get(scope, k.into()).filter(|v| !v.is_undefined()))
    } else {
        map.get(scope, k.into()).filter(|v| !v.is_undefined())
    };
    let out = match val {
        Some(v) => mk_typed_val(scope, sctx, Some(&k_str), v, is_computed)
            .unwrap_or_else(|| v8::null(scope).into()),
        None => v8::null(scope).into(),
    };
    ReturnValue::from_function_callback_info(info).set(out);
}

unsafe extern "C" fn cb_ro_get_all(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(sctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some((el, map, is_computed)) = get_inst_data(scope, sctx, args.this().into()) else {
        return;
    };
    let Some(k) = norm_key(scope, map, args.get(0)) else {
        return;
    };
    let k_str = k.to_rust_string_lossy(scope);
    let val = if is_computed {
        el.and_then(|el_obj| get_computed_prop(scope, el_obj, k))
            .or_else(|| map.get(scope, k.into()).filter(|v| !v.is_undefined()))
    } else {
        map.get(scope, k.into()).filter(|v| !v.is_undefined())
    };
    let out: Local<v8::Value> = match val {
        Some(v) => {
            let arr = v8::Array::new(scope, 1);
            if let Some(mv) = mk_typed_val(scope, sctx, Some(&k_str), v, is_computed) {
                arr.set_index(scope, 0, mv);
            }
            arr.into()
        }
        None => v8::null(scope).into(),
    };
    ReturnValue::from_function_callback_info(info).set(out);
}

unsafe extern "C" fn cb_ro_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(sctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some((el, map, is_computed)) = get_inst_data(scope, sctx, args.this().into()) else {
        return;
    };
    let Some(k) = norm_key(scope, map, args.get(0)) else {
        return;
    };
    let hit = if is_computed {
        el.and_then(|el_obj| get_computed_prop(scope, el_obj, k))
            .is_some()
            || map.has(scope, k.into()) == Some(true)
    } else {
        map.has(scope, k.into()) == Some(true)
    };
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, hit).into());
}

unsafe extern "C" fn cb_ro_entries(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(sctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some((el, map, is_computed)) = get_inst_data(scope, sctx, args.this().into()) else {
        return;
    };
    if is_computed {
        if let Some(el_obj) = el {
            fill_computed_map(scope, el_obj, map);
        }
    }
    let flat = map.as_array(scope);
    let pairs = flat.length() / 2;
    let out = v8::Array::new(scope, pairs as i32);
    for i in 0..pairs {
        let Some(k) = flat.get_index(scope, i * 2) else {
            continue;
        };
        let Some(v) = flat.get_index(scope, i * 2 + 1) else {
            continue;
        };
        let ks = k.to_rust_string_lossy(scope);
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, k);
        if let Some(mv) = mk_typed_val(scope, sctx, Some(&ks), v, is_computed) {
            pair.set_index(scope, 1, mv);
        }
        out.set_index(scope, i, pair.into());
    }
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_ro_for_each(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(sctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some((el, map, is_computed)) = get_inst_data(scope, sctx, args.this().into()) else {
        return;
    };
    if is_computed {
        if let Some(el_obj) = el {
            fill_computed_map(scope, el_obj, map);
        }
    }
    let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) else {
        fail(scope, "callback is not a function", None);
        return;
    };
    let this_arg = args.get(1);
    let flat = map.as_array(scope);
    let pairs = flat.length() / 2;
    for i in 0..pairs {
        let Some(k) = flat.get_index(scope, i * 2) else {
            continue;
        };
        let Some(v) = flat.get_index(scope, i * 2 + 1) else {
            continue;
        };
        let ks = k.to_rust_string_lossy(scope);
        let Some(mv) = mk_typed_val(scope, sctx, Some(&ks), v, is_computed) else {
            return;
        };
        let sz: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, map.size() as u32).into();
        if cb.call(scope, this_arg, &[mv, k, sz]).is_none() {
            return;
        }
    }
}

unsafe extern "C" fn cb_ro_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(sctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some((el, map, is_computed)) = get_inst_data(scope, sctx, args.this().into()) else {
        return;
    };
    if is_computed {
        if let Some(el_obj) = el {
            fill_computed_map(scope, el_obj, map);
        }
    }
    let flat = map.as_array(scope);
    let pairs = flat.length() / 2;
    let out = v8::Array::new(scope, pairs as i32);
    for i in 0..pairs {
        if let Some(k) = flat.get_index(scope, i * 2) {
            out.set_index(scope, i, k);
        }
    }
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_ro_values(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(sctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some((el, map, is_computed)) = get_inst_data(scope, sctx, args.this().into()) else {
        return;
    };
    if is_computed {
        if let Some(el_obj) = el {
            fill_computed_map(scope, el_obj, map);
        }
    }
    let flat = map.as_array(scope);
    let pairs = flat.length() / 2;
    let out = v8::Array::new(scope, pairs as i32);
    for i in 0..pairs {
        let Some(k) = flat.get_index(scope, i * 2) else {
            continue;
        };
        let ks = k.to_rust_string_lossy(scope);
        if let Some(v) = flat.get_index(scope, i * 2 + 1) {
            if let Some(mv) = mk_typed_val(scope, sctx, Some(&ks), v, is_computed) {
                out.set_index(scope, i, mv);
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(out.into());
}

// op: 0=append, 1=clear, 2=delete, 3=set
unsafe extern "C" fn cb_mp_mutate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let op = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(sctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some((el, map, _is_computed)) = get_inst_data(scope, sctx, args.this().into()) else {
        return;
    };
    match op {
        0 | 3 => {
            let Some(k) = norm_key(scope, map, args.get(0)) else {
                return;
            };
            let Some(v) = args.get(1).to_string(scope) else {
                return;
            };
            let _ = map.set(scope, k.into(), v.into());
            write_attr(scope, el, map);
        }
        1 => {
            map.clear();
            write_attr(scope, el, map);
        }
        2 => {
            let Some(k) = norm_key(scope, map, args.get(0)) else {
                return;
            };
            let hit = map.delete(scope, k.into()) == Some(true);
            write_attr(scope, el, map);
            ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, hit).into());
        }
        _ => {}
    }
}

fn new_weakmap<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, "WeakMap").unwrap();
    let ctor = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    ctor.new_instance(scope, &[])
}

/// Install `StylePropertyMapReadOnly` and `StylePropertyMap` and return the
/// shared `sctx` slot array for `htmlelement_api`.
pub(crate) fn install_stylemap_api<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let h: ObjHelpers = obj_helpers(scope, global)?;
    let sctx = v8::Array::new(scope, 7);
    let sctx_slot = alloc_patch_slot(scope, global, sctx.into());

    // Private CSSStyleValue face (constructor.name === 'CSSStyleValue')
    let css_val_ctor = v8::Object::new(scope);
    set_str(scope, css_val_ctor, "name", "CSSStyleValue");
    let css_val_proto = v8::Object::new(scope);
    let ck = v8::String::new(scope, "constructor").unwrap();
    let _ = css_val_proto.define_own_property(
        scope,
        ck.into(),
        css_val_ctor.into(),
        PropertyAttribute::DONT_ENUM,
    );
    if let Some(ts_fn) = make_native_fn(scope, cb_css_val_to_string, "toString", 0, Some(sctx_slot))
    {
        let tk = v8::String::new(scope, "toString").unwrap();
        let _ = css_val_proto.define_own_property(
            scope,
            tk.into(),
            ts_fn.into(),
            PropertyAttribute::DONT_ENUM,
        );
    }

    let val_slots = new_weakmap(scope, global)?;
    let inst_data = new_weakmap(scope, global)?;
    let attr_cache = new_weakmap(scope, global)?;
    let comp_cache = new_weakmap(scope, global)?;

    let (ro_ctor, ro_proto) = build_iface(
        scope,
        global,
        "StylePropertyMapReadOnly",
        0,
        cb_ro_ctor,
        None,
    )?;
    let (mp_ctor, mp_proto) = build_sub_iface(
        scope,
        global,
        "StylePropertyMap",
        0,
        "StylePropertyMapReadOnly",
        cb_mp_ctor,
        None,
    )?;

    sctx.set_index(scope, 0, css_val_proto.into());
    sctx.set_index(scope, 1, val_slots.into());
    sctx.set_index(scope, 2, inst_data.into());
    sctx.set_index(scope, 3, attr_cache.into());
    sctx.set_index(scope, 4, comp_cache.into());
    sctx.set_index(scope, 5, ro_proto.into());
    sctx.set_index(scope, 6, mp_proto.into());

    // StylePropertyMapReadOnly.prototype: size, get, getAll, has, entries, forEach, keys, values
    if let Some(g) = make_native_fn(scope, cb_ro_size, "get size", 0, Some(sctx_slot)) {
        let k: Local<Name> = v8::String::new(scope, "size").unwrap().into();
        define_accessor(scope, &h, ro_proto, k, Some(g), None, true, true);
    }
    define_method_on(scope, ro_proto, "get", 1, cb_ro_get, Some(sctx_slot));
    define_method_on(scope, ro_proto, "getAll", 1, cb_ro_get_all, Some(sctx_slot));
    define_method_on(scope, ro_proto, "has", 1, cb_ro_has, Some(sctx_slot));
    define_method_on(
        scope,
        ro_proto,
        "entries",
        0,
        cb_ro_entries,
        Some(sctx_slot),
    );
    define_method_on(
        scope,
        ro_proto,
        "forEach",
        1,
        cb_ro_for_each,
        Some(sctx_slot),
    );
    define_method_on(scope, ro_proto, "keys", 0, cb_ro_keys, Some(sctx_slot));
    define_method_on(scope, ro_proto, "values", 0, cb_ro_values, Some(sctx_slot));
    let ent_k = v8::String::new(scope, "entries").unwrap();
    if let Some(ent_fn) = ro_proto.get(scope, ent_k.into()) {
        let iter_sym = v8::Symbol::get_iterator(scope);
        let _ = ro_proto.define_own_property(
            scope,
            iter_sym.into(),
            ent_fn,
            PropertyAttribute::DONT_ENUM,
        );
    }
    seal_iface(scope, ro_ctor, ro_proto);

    // StylePropertyMap.prototype: append, clear, delete, set
    for (op, name, len) in [
        (0, "append", 2),
        (1, "clear", 0),
        (2, "delete", 1),
        (3, "set", 2),
    ] {
        let p = v8::Array::new(scope, 2);
        let op_v: Local<v8::Value> = v8::Integer::new(scope, op).into();
        p.set_index(scope, 0, op_v);
        p.set_index(scope, 1, sctx.into());
        let p_slot = alloc_patch_slot(scope, global, p.into());
        define_method_on(scope, mp_proto, name, len, cb_mp_mutate, Some(p_slot));
    }
    seal_iface(scope, mp_ctor, mp_proto);

    Some(sctx)
}
